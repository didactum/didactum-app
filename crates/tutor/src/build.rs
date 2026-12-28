//! The lesson builder: a bounded agent that turns one brief into one saved artifact, apart
//! from the chat turn that asked for it. It may look things up first, writes the body with
//! the full `make`, repairs what is refused and folds in changes the tutor sends meanwhile.

use std::collections::HashSet;
use std::future::Future;

use protocol::locale::{resolve_locale, Locale};
use protocol::types::{ChatMessage, LearnerProfile, SearchQuery, SearchScope};
use protocol::TutorStreamEvent;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tracing::warn;

use crate::arc::step_has_nothing_to_complete;
use crate::capabilities::{capability, direction, recent_formats_block, Richness, ARCHETYPES};
use crate::client::{
    http_status_of, resend_limit, AssistantToolCall, CancelToken, ChatCompletionMessage,
    CompletionResponse, InklingClient, StreamDelta, ToolDefinition,
};
use crate::engine::{
    append_text, assistant_history_text, build_user_message, execute_tool, extract_external_images,
    is_image_rejection_http_400, is_known_text_only_endpoint, is_text_only_model_rejection,
    mark_text_only_endpoint, messages_contain_image_url, parse_call_arguments,
    parse_external_didactum_tool, strip_image_urls_from_messages, tool_error_outcome,
    truncate_html, EndpointRecovery, ExternalAction, ExternalActionFilter, ExternalDelta,
    ExternalImage, ExternalTurnResult, RecoveryCause, MAX_GET_EXPLAINER_HTML_BYTES,
    UNREADY_BACKOFF,
};
use crate::error::TutorError;
use crate::make::{execute_make, extract_dk_source, TurnMade};
use crate::media::ProcessedAttachment;
use crate::prompt::{push_learner_profile, push_syllabus};
use crate::sketch::DraftTracker;
use crate::tools::{
    artifact_tool_def, tutor_tool_definitions, BuildPhase, BuildRequest, ExplainerReadResult,
    InferenceSample, LibraryOutline, TutorHost, TOOL_GET_EXPLAINER, TOOL_INSPECT_ATTACHMENT,
    TOOL_LINK_CONCEPTS, TOOL_LOAD_SKILL, TOOL_MAKE, TOOL_SEARCH_LIBRARY,
};

/// Model replies one build may take, besides those a change from the tutor buys.
pub const MAX_BUILDER_TURNS: usize = 6;
const MAX_MAKE_ATTEMPTS: usize = 3;
const MAX_STEER_TURNS: usize = 4;
const RECENT_MESSAGES: usize = 6;
const RECENT_CHARS: usize = 6_000;
pub const STEER_PREFIX: &str = "[STEER FROM TUTOR]: ";

const SYSTEM: &str = "You write one study artifact for Didactum. The tutor is talking with the learner; you are not. \
Finish by calling `make` once with the complete artifact, and write nothing else. \
Look something up (`search_library`, `get_explainer`, `inspect_attachment`, `load_skill`) only when the brief names a source or an artifact you were not given. \
Follow the brief. Check every number, formula and answer key. Math is $...$ inside Study Kit JSON and <span class=\"math\">...</span>, without dollars, in page HTML. It must read well in light and dark, in a pane 520px wide. \
Where the brief is silent, use the conversation to judge their level. \
A later [STEER FROM TUTOR] message changes the brief. \
If the brief concerns work they were set, teach the method on a different example and leave their own answer for them to find. \
To link the artifact to another, call `link_concepts` in the same reply as `make`, with `new` as the id of the one you are making. \
Write in the learner's language.";

const EXTERNAL_NOTE: &str = "\n\n\
HOW YOU ACT HERE\n\
Host shell, filesystem, browser and MCP tools are off: never call one (except `read_file` on a staged attachment path listed below).\n\
Call Didactum's tools by writing a tag in your reply:\n\
<didactum_tool>{\"name\":\"<tool>\",\"arguments\":{...}}</didactum_tool>\n\
- Tags run after your reply ends. Their results come back in the next message.\n\
- Never wrap a tag in a code fence. Inside JSON strings escape every double quote, backslash and newline.\n\
\n\
TOOLS (JSON Schema)\n";

/// Everything a build is written from.
#[derive(Debug, Clone)]
pub struct BuildInput {
    pub request: BuildRequest,
    pub recent: Vec<ChatMessage>,
    pub attachments: Vec<ProcessedAttachment>,
    /// The artifact a new version is being made of.
    pub base: Option<ExplainerReadResult>,
    /// The artifact a quiz or deck is drawn from.
    pub source: Option<ExplainerReadResult>,
    pub outline: LibraryOutline,
    pub profile: Option<LearnerProfile>,
    /// `(id, title)` of saved artifacts on the same subject, from [`related_in_library`].
    pub related: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildOutcome {
    pub explainer_id: String,
    pub version: Option<i64>,
    /// Nothing in it waits for the learner to finish.
    pub passive: bool,
    pub summary: String,
    /// Changes that arrived too late to go into this version.
    pub unabsorbed_steer: Vec<String>,
}

#[derive(Debug)]
pub enum BuildError {
    Cancelled,
    /// The model never produced an artifact that could be saved.
    Refused(String),
    Server(TutorError),
}

/// Whether a finished draft may be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveGate {
    Go,
    /// The brief changed while drafting.
    Steer(Vec<String>),
    /// The build is no longer wanted.
    Stopped,
}

/// The builder's line to whoever owns the build.
pub trait BuildControl: Send + Sync {
    /// Changes the tutor sent since the last look.
    fn take_steer(&self) -> Vec<String>;
    /// Move to `saving`, unless the build was stopped or (with `accept_steer`) changed.
    fn begin_save(&self, accept_steer: bool) -> SaveGate;
    /// A refused save: back to `building`. False when the build is no longer ours.
    fn save_refused(&self, error: &str) -> bool;
    fn progress(&self, phase: BuildPhase, outline: &[String], items: u32);
}

/// Research tools, the full `make` and `link_concepts`. Nothing that talks to the learner.
pub fn builder_tool_definitions() -> Vec<ToolDefinition> {
    const NAMES: &[&str] = &[
        TOOL_GET_EXPLAINER,
        TOOL_INSPECT_ATTACHMENT,
        TOOL_LINK_CONCEPTS,
        TOOL_LOAD_SKILL,
        TOOL_MAKE,
        TOOL_SEARCH_LIBRARY,
    ];
    tutor_tool_definitions()
        .into_iter()
        .filter(|d| NAMES.contains(&d.function.name.as_str()))
        .map(|d| match d.function.name.as_str() {
            // The builder has no board to point to.
            TOOL_MAKE => artifact_tool_def(TOOL_MAKE, ""),
            _ => d,
        })
        .collect()
}

/// The same for every build of one kind, so the server can keep it cached.
pub fn builder_system_text(kind: &str) -> String {
    let playbook = match kind {
        "lesson" | "explainer" => crate::skills::find_skill("kit"),
        "slideshow" => crate::skills::find_skill("slideshow"),
        _ => None,
    };
    match playbook {
        Some(skill) => format!("{SYSTEM}\n\nPLAYBOOK {}\n{}", skill.id, skill.instructions),
        None => SYSTEM.to_string(),
    }
}

/// Fix what the tutor asked for, so the builder cannot retarget a build.
pub fn pin_args(args: &mut Value, request: &BuildRequest) {
    let Some(object) = args.as_object_mut() else {
        return;
    };
    for key in [
        "step",
        "explainer_id",
        "explainerId",
        "subject_name",
        "subjectName",
        "topic_name",
        "topicName",
        "source_explainer_id",
        "sourceExplainerId",
    ] {
        object.remove(key);
    }
    let pinned = [
        ("kind", Some(json!(request.kind))),
        ("title", Some(json!(request.title))),
        ("update", request.update.as_ref().map(|v| json!(v))),
        ("source", request.source.as_ref().map(|v| json!(v))),
        ("subject", request.subject.as_ref().map(|v| json!(v))),
        ("topic", request.topic.as_ref().map(|v| json!(v))),
        ("difficulty", request.difficulty.as_ref().map(|v| json!(v))),
        ("minutes", request.minutes.map(|v| json!(v))),
    ];
    for (key, value) in pinned {
        match value {
            Some(value) => object.insert(key.to_string(), value),
            None => object.remove(key),
        };
    }
}

fn recent_conversation(recent: &[ChatMessage]) -> String {
    let mut lines = Vec::new();
    let mut budget = RECENT_CHARS;
    for message in recent.iter().rev().take(RECENT_MESSAGES) {
        let (role, text) = match message.role.as_str() {
            "user" => ("Learner", message.content.clone()),
            "assistant" => ("Tutor", assistant_history_text(message)),
            _ => continue,
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let kept: String = text.chars().take(budget).collect();
        budget -= kept.chars().count();
        lines.push(format!("{role}: {kept}"));
        if budget == 0 {
            break;
        }
    }
    lines.reverse();
    lines.join("\n\n")
}

fn push_artifact(text: &mut String, heading: &str, read: &ExplainerReadResult) {
    let summary = &read.detail.summary;
    // Compiled kinds carry their source; it is smaller and truer than the page.
    let body = extract_dk_source(&read.html)
        .map(|source| source.to_string())
        .unwrap_or_else(|| truncate_html(&read.html, MAX_GET_EXPLAINER_HTML_BYTES));
    text.push_str(&format!(
        "\n\n## {heading}\n{} \u{201c}{}\u{201d} (id {})\n{body}",
        summary.kind.as_str(),
        summary.title,
        summary.id
    ));
    for card in &read.detail.flashcards {
        text.push_str(&format!("\nCard: {} | {}", card.front, card.back));
    }
}

const MAX_RELATED: usize = 5;
const MAX_RELATED_WORDS: usize = 4;

/// Up to five saved artifacts whose text shares the most words with the title, so the builder
/// can link to them without spending a turn on a search. A failed search only means none.
pub async fn related_in_library(host: &dyn TutorHost, request: &BuildRequest) -> Vec<(String, String)> {
    let mut words: Vec<&str> = request
        .title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4 || (!w.is_ascii() && w.chars().count() >= 2))
        .collect();
    // The longest words say the most about the subject; "the" and "how" never get here.
    words.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
    words.dedup();
    words.truncate(MAX_RELATED_WORDS);

    let skip = [request.update.as_deref(), request.source.as_deref()];
    let mut found: Vec<(usize, String, String)> = Vec::new();
    for word in words {
        let query = SearchQuery {
            q: word.to_string(),
            scope: Some(SearchScope::Explainers),
            limit: Some(MAX_RELATED * 2),
            ..SearchQuery::default()
        };
        for hit in host.search_library(query).await.unwrap_or_default() {
            if skip.contains(&Some(hit.id.as_str())) {
                continue;
            }
            match found.iter_mut().find(|(_, id, _)| *id == hit.id) {
                Some(seen) => seen.0 += 1,
                None => found.push((1, hit.id, hit.title)),
            }
        }
    }
    // Stable, so equal counts keep the search's own ranking.
    found.sort_by_key(|(count, ..)| std::cmp::Reverse(*count));
    found.truncate(MAX_RELATED);
    found.into_iter().map(|(_, id, title)| (id, title)).collect()
}

/// The shape and elements to build with, the syntax for those elements alone, and what the last
/// lessons looked like. It follows the brief, so the system text stays the same for every build of
/// a kind and the server keeps it cached. A change that asks for no new shape gets none of this.
fn push_direction(text: &mut String, input: &BuildInput) {
    let request = &input.request;
    let asked = request.archetype.is_some() || !request.blend.is_empty();
    let page = matches!(request.kind.as_str(), "lesson" | "explainer");
    let shaped = page || matches!(request.kind.as_str(), "notebook" | "slideshow");
    if !shaped || (request.update.is_some() && !asked) {
        return;
    }
    let recent = &input.outline.recent_formats;
    let way = direction(request.archetype.as_deref(), &request.blend, recent, request.subject.as_deref());
    if page || request.archetype.is_some() {
        if let Some((id, means)) =
            ARCHETYPES.iter().find(|(id, _)| way.archetype.as_deref() == Some(*id))
        {
            text.push_str(&format!("\narchetype: {id} ({means})"));
        }
    }
    if page {
        text.push_str(&format!("\nblend: {}", way.blend.join(" + ")));
        if !asked {
            text.push_str(" (a fresh start; change it if the brief calls for something else)");
        }
        text.push_str("\n\n## Syntax for this blend");
        for part in way.blend.iter().filter_map(|id| capability(id)) {
            text.push_str(&format!("\n{}: {}", part.id, part.lesson_snippet));
        }
        text.push('\n');
    }
    text.push_str(&recent_formats_block(recent));
}

fn user_message(input: &BuildInput) -> ChatCompletionMessage {
    let request = &input.request;
    let mut text = String::new();
    push_syllabus(&mut text, input.outline.syllabus.as_ref());
    push_learner_profile(&mut text, input.profile.as_ref());
    let conversation = recent_conversation(&input.recent);
    if !conversation.is_empty() {
        text.push_str("\n## Conversation\n");
        text.push_str(&conversation);
    }
    if let Some(base) = &input.base {
        push_artifact(&mut text, "The artifact to change", base);
    }
    if let Some(source) = &input.source {
        push_artifact(&mut text, "Draw it from this artifact", source);
    }
    if !input.related.is_empty() {
        text.push_str("\n\n## Already in their library");
        for (id, title) in &input.related {
            text.push_str(&format!("\n- \u{201c}{title}\u{201d} (id {id})"));
        }
    }
    if !request.user_text.trim().is_empty() {
        text.push_str(&format!(
            "\n\n## The learner's words\n{}",
            request.user_text.trim()
        ));
    }
    text.push_str(&format!(
        "\n\n## Brief\nkind: {}\ntitle: {}\n{}",
        request.kind,
        request.title,
        request.brief.trim()
    ));
    push_direction(&mut text, input);
    build_user_message(&text, &input.attachments)
}

/// One tool call out of a model reply.
struct Call {
    id: String,
    name: String,
    args: Result<Value, String>,
}

enum Step {
    Done(Box<BuildOutcome>),
    /// Send these back and let the model reply again.
    Again {
        /// `(call id, tool name, result)`, one per call.
        results: Vec<(String, String, String)>,
        followups: Vec<String>,
    },
}

/// What one build carries from reply to reply, whichever model writes it.
struct Run<'a> {
    input: &'a BuildInput,
    host: &'a dyn TutorHost,
    control: &'a dyn BuildControl,
    locale: Locale,
    attempts: usize,
    steer_turns: usize,
    outline: Vec<String>,
    items: u32,
}

impl<'a> Run<'a> {
    fn new(input: &'a BuildInput, host: &'a dyn TutorHost, control: &'a dyn BuildControl) -> Self {
        let language = input.profile.as_ref().map_or("", |p| p.language.as_str());
        Self {
            input,
            host,
            control,
            locale: resolve_locale(language),
            attempts: 0,
            steer_turns: 0,
            outline: Vec::new(),
            items: 0,
        }
    }

    fn turn_limit(&self) -> usize {
        MAX_BUILDER_TURNS + self.steer_turns
    }

    fn drafting(&mut self, event: TutorStreamEvent) {
        if let TutorStreamEvent::Drafting { outline, items, .. } = event {
            self.control.progress(BuildPhase::Drafting, &outline, items);
            self.outline = outline;
            self.items = items;
        }
    }

    /// Changes sent since the last reply, as user turns for the next one.
    fn steers(&mut self) -> Vec<String> {
        let notes = self.control.take_steer();
        if !notes.is_empty() {
            self.steer_turns = (self.steer_turns + 1).min(MAX_STEER_TURNS);
        }
        notes
            .into_iter()
            .map(|n| format!("{STEER_PREFIX}{n}"))
            .collect()
    }

    /// Count a reply that saved nothing, and give up after the last one.
    fn failed_attempt(&mut self, why: &str) -> Result<(), BuildError> {
        self.attempts += 1;
        if self.attempts >= MAX_MAKE_ATTEMPTS {
            return Err(BuildError::Refused(why.to_string()));
        }
        Ok(())
    }

    async fn read_tool(&mut self, call: &Call) -> String {
        let args = match &call.args {
            Ok(args) => args,
            Err(e) => return tool_error_outcome(&call.id, &call.name, e).compact_json,
        };
        match call.name.as_str() {
            TOOL_SEARCH_LIBRARY
            | TOOL_GET_EXPLAINER
            | TOOL_INSPECT_ATTACHMENT
            | TOOL_LOAD_SKILL => {
                self.control.progress(BuildPhase::Researching, &[], 0);
                execute_tool(
                    &call.id,
                    &call.name,
                    args,
                    self.host,
                    self.locale,
                    &self.input.attachments,
                    &mut None,
                    &mut TurnMade::default(),
                )
                .await
                .compact_json
            }
            TOOL_LINK_CONCEPTS => {
                json!({ "ok": false, "error": "Call `link_concepts` in the same reply as `make`." })
                    .to_string()
            }
            other => json!({ "ok": false, "error": format!("`{other}` is not available here.") })
                .to_string(),
        }
    }

    async fn link(&self, call: &Call, made: &str) {
        let Ok(mut args) = call.args.clone() else {
            return;
        };
        if let Some(object) = args.as_object_mut() {
            for value in object.values_mut().filter(|v| v.as_str() == Some("new")) {
                *value = json!(made);
            }
        }
        let outcome = execute_tool(
            &call.id,
            &call.name,
            &args,
            self.host,
            self.locale,
            &[],
            &mut None,
            &mut TurnMade::default(),
        )
        .await;
        if !outcome.record.ok {
            warn!(result = %outcome.compact_json, "the builder's link was refused");
        }
    }

    /// Run one reply's tool calls.
    async fn handle(&mut self, calls: &[Call]) -> Result<Step, BuildError> {
        let make_at = calls.iter().position(|c| c.name == TOOL_MAKE);
        let Some(make_at) = make_at else {
            let mut results = Vec::new();
            for call in calls {
                let result = self.read_tool(call).await;
                results.push((call.id.clone(), call.name.clone(), result));
            }
            let mut followups = Vec::new();
            if calls.is_empty() {
                let nudge = "Call `make` now with the complete artifact.";
                self.failed_attempt("The builder wrote no artifact.")?;
                followups.push(nudge.to_string());
            }
            return Ok(Step::Again { results, followups });
        };

        let answer = |make_result: String, other: &str| -> Vec<(String, String, String)> {
            calls
                .iter()
                .enumerate()
                .map(|(at, c)| {
                    let result = if at == make_at {
                        make_result.clone()
                    } else {
                        other.to_string()
                    };
                    (c.id.clone(), c.name.clone(), result)
                })
                .collect()
        };
        let not_run = json!({ "ok": false, "error": "Not run: `make` did not save." }).to_string();

        let mut args = match &calls[make_at].args {
            Ok(args) => args.clone(),
            Err(e) => {
                self.failed_attempt(e)?;
                let error = format!("`make` arguments were not valid JSON ({e}). Nothing was saved. Call it again, shorter.");
                let result = tool_error_outcome(&calls[make_at].id, TOOL_MAKE, &error).compact_json;
                return Ok(Step::Again {
                    results: answer(result, &not_run),
                    followups: Vec::new(),
                });
            }
        };
        pin_args(&mut args, &self.input.request);

        match self.control.begin_save(self.steer_turns < MAX_STEER_TURNS) {
            SaveGate::Go => {}
            SaveGate::Stopped => return Err(BuildError::Cancelled),
            SaveGate::Steer(notes) => {
                self.steer_turns += 1;
                self.control
                    .progress(BuildPhase::Drafting, &self.outline, self.items);
                let held = json!({ "ok": false, "status": "not_saved", "error": "The brief changed. Call `make` again with the change." }).to_string();
                return Ok(Step::Again {
                    results: answer(held.clone(), &held),
                    followups: notes
                        .into_iter()
                        .map(|n| format!("{STEER_PREFIX}{n}"))
                        .collect(),
                });
            }
        }

        let mut turn = TurnMade {
            user_text: self.input.request.user_text.clone(),
            open_explainer_id: self.input.request.open_explainer_id.clone(),
            blend: self.input.request.blend.clone(),
            // The last attempt saves whatever renders: a plain lesson beats none.
            richness: match self.attempts {
                0 => Richness::Blend,
                n if n + 1 < MAX_MAKE_ATTEMPTS => Richness::NotBare,
                _ => Richness::Any,
            },
            ..TurnMade::default()
        };
        let outcome = execute_make(self.host, &args, self.locale, None, &mut turn).await;
        let saved = outcome
            .record
            .explainer_id
            .clone()
            .filter(|_| outcome.record.ok);
        let Some(explainer_id) = saved else {
            if !self.control.save_refused(&outcome.compact_json) {
                return Err(BuildError::Cancelled);
            }
            self.failed_attempt(&outcome.compact_json)?;
            return Ok(Step::Again {
                results: answer(outcome.compact_json, &not_run),
                followups: Vec::new(),
            });
        };

        for call in calls.iter().filter(|c| c.name == TOOL_LINK_CONCEPTS) {
            self.link(call, &explainer_id).await;
        }
        let read = self.host.get_explainer(&explainer_id).await.ok();
        Ok(Step::Done(Box::new(BuildOutcome {
            version: read.as_ref().map(|r| r.detail.summary.current_version),
            passive: step_has_nothing_to_complete(
                &self.input.request.kind,
                read.as_ref().map(|r| r.html.as_str()),
            ),
            summary: outcome.record.summary,
            unabsorbed_steer: self.control.take_steer(),
            explainer_id,
        })))
    }
}

/// The builder on an OpenAI-compatible server.
pub struct LessonBuilderAgent {
    client: InklingClient,
    recovery: Option<EndpointRecovery>,
}

impl LessonBuilderAgent {
    pub fn new(client: InklingClient) -> Self {
        Self {
            client,
            recovery: None,
        }
    }

    pub fn with_endpoint_recovery(mut self, recovery: EndpointRecovery) -> Self {
        self.recovery = Some(recovery);
        self
    }

    pub async fn run(
        &self,
        input: &BuildInput,
        host: &dyn TutorHost,
        control: &dyn BuildControl,
        cancel: &CancelToken,
    ) -> Result<BuildOutcome, BuildError> {
        let tools = builder_tool_definitions();
        let mut run = Run::new(input, host, control);
        let mut messages = vec![
            ChatCompletionMessage::system(builder_system_text(&input.request.kind)),
            user_message(input),
        ];
        let mut client = self.client.clone();
        let mut turn = 0;
        control.progress(BuildPhase::Drafting, &[], 0);

        while turn < run.turn_limit() {
            for note in run.steers() {
                push_user(&mut messages, note);
            }
            let response = self
                .complete(&mut client, &mut messages, &tools, &mut run, cancel)
                .await?;
            host.record_inference(InferenceSample {
                usage: response.usage.clone(),
                timing: response.timing,
                finish_reason: response.finish_reason.clone(),
                tool_calls: response.tool_calls.len(),
            });
            turn += 1;

            let truncated = response.finish_reason.as_deref() == Some("length");
            let calls: Vec<Call> = response
                .tool_calls
                .iter()
                .map(|tc| {
                    let name = tc.function.name.trim().to_string();
                    let args = parse_call_arguments(&name, &tc.function.arguments);
                    Call {
                        id: tc.id.clone(),
                        name,
                        args,
                    }
                })
                .collect();
            if calls.is_empty() {
                client = client.without_thinking();
            }
            if truncated {
                warn!("a builder reply was cut off by the token limit");
            }
            match run.handle(&calls).await? {
                Step::Done(outcome) => return Ok(*outcome),
                Step::Again { results, followups } => {
                    messages.push(ChatCompletionMessage::assistant(
                        response.content,
                        sendable(&response.tool_calls, &calls),
                    ));
                    for (id, name, result) in results {
                        messages.push(ChatCompletionMessage::tool_result(id, name, result));
                    }
                    for followup in followups {
                        push_user(&mut messages, followup);
                    }
                }
            }
        }
        Err(BuildError::Refused(
            "The builder ran out of turns.".to_string(),
        ))
    }

    /// One streamed reply, reporting the draft as it grows. A request that fails before
    /// showing anything is sent again once the server can take it.
    async fn complete(
        &self,
        client: &mut InklingClient,
        messages: &mut [ChatCompletionMessage],
        tools: &[ToolDefinition],
        run: &mut Run<'_>,
        cancel: &CancelToken,
    ) -> Result<CompletionResponse, BuildError> {
        let base_url = self.client.config().base_url.clone();
        let model = self.client.config().model.clone();
        if is_known_text_only_endpoint(&base_url, &model) && messages_contain_image_url(messages) {
            strip_image_urls_from_messages(messages);
        }
        let mut resends = 0;
        loop {
            let mut drafts = DraftTracker::new();
            let mut makes = HashSet::new();
            let mut shown = false;
            let attempt = client
                .stream_chat_completion(messages, tools, cancel, |delta| {
                    shown = true;
                    if let StreamDelta::ToolCall {
                        index,
                        name,
                        arguments,
                    } = delta
                    {
                        if name == TOOL_MAKE {
                            makes.insert(index);
                        }
                        if makes.contains(&index) {
                            if let Some(event) =
                                drafts.push("", &index.to_string(), TOOL_MAKE, 0, &arguments)
                            {
                                run.drafting(event);
                            }
                        }
                    }
                })
                .await;
            let err = match attempt {
                Ok(response) => return Ok(response),
                Err(err) => err,
            };
            if cancel.is_cancelled() {
                return Err(BuildError::Cancelled);
            }
            if !shown && messages_contain_image_url(messages) && is_image_rejection_http_400(&err) {
                if is_text_only_model_rejection(&err) {
                    mark_text_only_endpoint(&base_url, &model);
                }
                strip_image_urls_from_messages(messages);
                continue;
            }
            let (Some(recovery), Some(pause)) = (&self.recovery, UNREADY_BACKOFF.get(resends))
            else {
                return Err(BuildError::Server(err));
            };
            if shown || resends >= resend_limit(&err) {
                return Err(BuildError::Server(err));
            }
            let cause = if http_status_of(&err) == Some(507) {
                RecoveryCause::OutOfMemory
            } else {
                RecoveryCause::Unready
            };
            let endpoint = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(BuildError::Cancelled),
                endpoint = async {
                    tokio::time::sleep(*pause).await;
                    recovery(cause).await
                } => endpoint,
            };
            let Some((base_url, api_key)) = endpoint else {
                return Err(BuildError::Server(err));
            };
            resends += 1;
            *client = client.with_endpoint(base_url, api_key);
        }
    }
}

/// Calls as they go back into the transcript: unreadable arguments become `{}`, which every
/// server's template accepts.
fn sendable(raw: &[AssistantToolCall], parsed: &[Call]) -> Vec<AssistantToolCall> {
    raw.iter()
        .zip(parsed)
        .map(|(call, parsed)| {
            let mut call = call.clone();
            call.function.arguments = match &parsed.args {
                Ok(args) => args.to_string(),
                Err(_) => "{}".to_string(),
            };
            call
        })
        .collect()
}

/// Add a user turn, merging into one that is already last.
fn push_user(messages: &mut Vec<ChatCompletionMessage>, text: String) {
    match messages.last_mut().filter(|m| m.role == "user") {
        Some(last) => append_text(last, &text),
        None => messages.push(ChatCompletionMessage::user_text(text)),
    }
}

/// The same loop over `<didactum_tool>` tags, for CLI models. `generate` has the shape
/// [`crate::engine::run_external_turn_multimodal`] takes.
pub async fn run_external_builder_agent<F, Fut>(
    input: &BuildInput,
    host: &dyn TutorHost,
    control: &dyn BuildControl,
    cancel: &CancelToken,
    mut generate: F,
) -> Result<BuildOutcome, BuildError>
where
    F: FnMut(String, String, Vec<ExternalImage>, Box<dyn FnMut(ExternalDelta) + Send>) -> Fut,
    Fut: Future<Output = Result<ExternalTurnResult, TutorError>>,
{
    let definitions = builder_tool_definitions();
    let functions: Vec<_> = definitions.iter().map(|d| &d.function).collect();
    let system = format!(
        "{}{EXTERNAL_NOTE}{}",
        builder_system_text(&input.request.kind),
        serde_json::to_string(&functions).unwrap_or_default()
    );
    let images = extract_external_images(&input.attachments);
    let mut prompt = match user_message(input).content {
        Some(crate::client::MessageContent::Text(text)) => text,
        Some(crate::client::MessageContent::Parts(parts)) => parts
            .into_iter()
            .filter_map(|p| match p {
                crate::client::ContentPart::Text { text } => Some(text),
                crate::client::ContentPart::ImageUrl { .. } => None,
            })
            .collect(),
        None => String::new(),
    };
    let mut run = Run::new(input, host, control);
    let mut turn = 0;
    control.progress(BuildPhase::Drafting, &[], 0);

    while turn < run.turn_limit() {
        for note in run.steers() {
            prompt.push_str(&format!("\n\n{note}"));
        }
        if cancel.is_cancelled() {
            return Err(BuildError::Cancelled);
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let on_event: Box<dyn FnMut(ExternalDelta) + Send> = Box::new(move |event| {
            let _ = tx.send(event);
        });
        let mut reply = std::pin::pin!(generate(
            system.clone(),
            prompt.clone(),
            images.clone(),
            on_event
        ));
        let mut filter = ExternalActionFilter::with_stage_id("build");
        let mut drafts = DraftTracker::new();
        let mut feed = |event: ExternalDelta, run: &mut Run<'_>| match event {
            ExternalDelta::Text(chunk) => {
                filter.push(&chunk, |_| {});
                for event in filter.take_drafts() {
                    if matches!(&event, TutorStreamEvent::Drafting { tool, .. } if tool == TOOL_MAKE)
                    {
                        run.drafting(event);
                    }
                }
            }
            ExternalDelta::Draft { key, tool, chunk } if tool.as_deref() == Some(TOOL_MAKE) => {
                if let Some(event) = drafts.push("", &key, TOOL_MAKE, 0, &chunk) {
                    run.drafting(event);
                }
            }
            ExternalDelta::Draft { .. } | ExternalDelta::Thinking(_) => {}
        };
        let result = loop {
            tokio::select! {
                biased;
                Some(event) = rx.recv() => feed(event, &mut run),
                result = &mut reply => break result,
            }
        };
        while let Ok(event) = rx.try_recv() {
            feed(event, &mut run);
        }
        if cancel.is_cancelled() {
            return Err(BuildError::Cancelled);
        }
        let result = result.map_err(BuildError::Server)?;
        host.record_inference(InferenceSample {
            usage: result.usage,
            timing: result.timing,
            finish_reason: None,
            tool_calls: 0,
        });
        turn += 1;

        let (_, actions) = filter.finish(|_| {});
        let mut echo = String::new();
        let calls: Vec<Call> = actions
            .iter()
            .enumerate()
            .map(|(at, ExternalAction::DidactumTool(raw))| {
                echo.push_str(&format!("\n<didactum_tool>{raw}</didactum_tool>"));
                let id = format!("build-{turn}-{at}");
                match parse_external_didactum_tool(raw) {
                    Ok((name, args)) => Call {
                        id,
                        name,
                        args: Ok(args),
                    },
                    // Unreadable envelopes are almost always a long `make`.
                    Err(e) => Call {
                        id,
                        name: TOOL_MAKE.to_string(),
                        args: Err(e),
                    },
                }
            })
            .collect();
        match run.handle(&calls).await? {
            Step::Done(outcome) => return Ok(*outcome),
            Step::Again { results, followups } => {
                if !echo.is_empty() {
                    prompt.push_str(&format!(
                        "\n\n## Your previous reply{echo}\n\n## Tool results"
                    ));
                    for (_, name, result) in results {
                        prompt.push_str(&format!("\n{name}: {result}"));
                    }
                }
                for followup in followups {
                    prompt.push_str(&format!("\n\n{followup}"));
                }
            }
        }
    }
    Err(BuildError::Refused(
        "The builder ran out of turns.".to_string(),
    ))
}
