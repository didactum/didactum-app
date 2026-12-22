use std::future::Future;
use protocol::escape::{escape_html, escape_script_json};
use protocol::quiz;
use protocol::text::{collapse_whitespace, is_unspaced_script, reading_len, sentences, truncate_chars};
use std::pin::Pin;

use protocol::constants::limits;
use protocol::locale::Locale;
use protocol::types::{
    Difficulty, ExplainerDetail, ExplainerKind, ExplainerSummary, LearnerProfile, LinkRelation,
    SearchHit, SearchQuery, SearchScope, StudyStats, Subject,
};
use protocol::validation::{is_slug, slugify};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::client::ToolDefinition;
use crate::error::TutorError;
use crate::sanitizer::{
    replace_slide, sanitize_explainer_html, sanitize_fragment, slide_id_from, SanitizeReport, DECK_THEMES,
    SLIDE_LAYOUTS,
};
use crate::skills::{all_skills, SkillRegistry};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryOutline {
    pub subjects: Vec<Subject>,
    pub recent_explainers: Vec<ExplainerSummary>,
    pub stats: Option<StudyStats>,
    /// The active canonical syllabus lessons must be filed under; `None` when switched off.
    #[serde(default)]
    pub syllabus: Option<SyllabusOutline>,
    /// Open wrong beliefs, most repeated first; the prompt lists them as `[ACTIVE MISCONCEPTIONS]`.
    #[serde(default)]
    pub active_misconceptions: Vec<ActiveMisconception>,
}

/// The names the tutor may file under: the active syllabus' subjects and their units.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyllabusOutline {
    pub name: String,
    pub subjects: Vec<SyllabusOutlineSubject>,
    #[serde(default)]
    pub target_date: Option<i64>,
    #[serde(default)]
    pub days_remaining: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyllabusOutlineSubject {
    pub name: String,
    pub topics: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateExplainerRequest {
    pub title: String,
    pub slug: String,
    pub kind: ExplainerKind,
    pub difficulty: Difficulty,
    pub summary: String,
    pub subject_name: Option<String>,
    pub topic_name: Option<String>,
    pub tags: Vec<String>,
    pub html: String,
    pub version_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchExplainerRequest {
    pub explainer_id: String,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub difficulty: Option<Difficulty>,
    pub tags: Option<Vec<String>>,
    pub html: String,
    pub version_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuizQuestionInput {
    pub prompt: String,
    pub choices: Vec<String>,
    pub correct_index: usize,
    pub explanation: String,
    #[serde(default)]
    pub concept: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateQuizRequest {
    pub title: String,
    pub slug: String,
    pub summary: String,
    pub difficulty: Difficulty,
    pub subject_name: Option<String>,
    pub topic_name: Option<String>,
    pub tags: Vec<String>,
    pub questions: Vec<QuizQuestionInput>,
    pub html: String,
    pub source_explainer_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashcardInput {
    pub front: String,
    pub back: String,
    #[serde(default)]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateFlashcardsRequest {
    pub explainer_id: Option<String>,
    pub title: Option<String>,
    pub slug: Option<String>,
    pub subject_name: Option<String>,
    pub topic_name: Option<String>,
    pub tags: Vec<String>,
    pub cards: Vec<FlashcardInput>,
    pub deck_html: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizeLibraryAction {
    List,
    #[default]
    UpdateItem,
    DeleteItem,
    CreateSubject,
    RenameSubject,
    DeleteSubject,
    RenameTopic,
    DeleteTopic,
}

impl OrganizeLibraryAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::List => "list",
            Self::UpdateItem => "update_item",
            Self::DeleteItem => "delete_item",
            Self::CreateSubject => "create_subject",
            Self::RenameSubject => "rename_subject",
            Self::DeleteSubject => "delete_subject",
            Self::RenameTopic => "rename_topic",
            Self::DeleteTopic => "delete_topic",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "list" => Some(Self::List),
            "update_item" => Some(Self::UpdateItem),
            "delete_item" => Some(Self::DeleteItem),
            "create_subject" => Some(Self::CreateSubject),
            "rename_subject" => Some(Self::RenameSubject),
            "delete_subject" => Some(Self::DeleteSubject),
            "rename_topic" => Some(Self::RenameTopic),
            "delete_topic" => Some(Self::DeleteTopic),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeLibraryRequest {
    pub action: OrganizeLibraryAction,
    pub explainer_id: Option<String>,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub kind: Option<ExplainerKind>,
    pub difficulty: Option<Difficulty>,
    /// Subject name, id, or slug; `Some("")` on `update_item` clears/unfiles the subject.
    pub subject_name: Option<String>,
    /// Topic name, id, or slug; `Some("")` on `update_item` clears the topic.
    pub topic_name: Option<String>,
    pub new_name: Option<String>,
    pub tags: Option<Vec<String>>,
    pub pinned: Option<bool>,
    pub subject_color: Option<String>,
    pub subject_icon: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkConceptsRequest {
    pub source_id: String,
    pub target_id: String,
    pub relation: LinkRelation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogMasteryRequest {
    pub explainer_id: String,
    pub mastery_score: f64,
    pub notes: Option<String>,
    pub missed_concepts: Vec<String>,
    /// Wrong beliefs the learner showed, each with the correction that repaired it. Persisted by the host.
    #[serde(default)]
    pub misconceptions: Vec<MisconceptionNote>,
    /// Open misconception IDs or concept names the learner just repaired.
    #[serde(default)]
    pub resolved_misconceptions: Vec<String>,
}

/// One wrong belief the tutor saw, as `log_mastery` carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MisconceptionNote {
    pub concept: String,
    pub wrong_belief: String,
    pub correction: String,
}

/// An open wrong belief as the system prompt lists it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveMisconception {
    #[serde(default)]
    pub id: String,
    pub concept: String,
    pub wrong_belief: String,
    pub correction: String,
    pub hits: i64,
}

/// What `save_learner_profile` carries: the three SETUP answers plus any bracket the learner
/// changed. Unset brackets keep their current value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveLearnerProfileRequest {
    pub who: Option<String>,
    pub location: Option<String>,
    pub use_case: Option<String>,
    pub level: Option<String>,
    pub answer_length: Option<String>,
    pub hates: Option<String>,
    pub language: Option<String>,
    #[serde(default)]
    pub exam_date: Option<String>,
}

impl SaveLearnerProfileRequest {
    /// Layer this request over `base` and mark the result configured.
    pub fn apply_to(self, base: LearnerProfile) -> LearnerProfile {
        LearnerProfile {
            configured: true,
            who: self.who.unwrap_or(base.who),
            location: self.location.unwrap_or(base.location),
            use_case: self.use_case.unwrap_or(base.use_case),
            level: self.level.unwrap_or(base.level),
            answer_length: self.answer_length.unwrap_or(base.answer_length),
            sources: base.sources,
            hates: self.hates.unwrap_or(base.hates),
            risk: base.risk,
            language: self.language.unwrap_or(base.language),
        }
    }

    /// The profile this request alone describes (defaults for everything it leaves out).
    pub fn into_profile(self) -> LearnerProfile {
        self.apply_to(LearnerProfile::default())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainerWriteResult {
    pub explainer_id: String,
    pub slug: String,
    pub title: String,
    pub version: i64,
    pub subject_name: Option<String>,
    pub topic_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashcardsWriteResult {
    pub explainer_id: String,
    pub slug: Option<String>,
    pub version: Option<i64>,
    pub card_ids: Vec<String>,
    pub deck_created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryTopicEntry {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub item_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySubjectEntry {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub color: String,
    pub icon: String,
    pub item_count: i64,
    pub topics: Vec<LibraryTopicEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryItemEntry {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub kind: ExplainerKind,
    pub difficulty: Difficulty,
    pub subject_name: Option<String>,
    pub topic_name: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
    pub mastery_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum OrganizeLibraryResult {
    List {
        subjects: Vec<LibrarySubjectEntry>,
        items: Vec<LibraryItemEntry>,
    },
    UpdateItem {
        explainer_id: String,
        title: String,
        kind: ExplainerKind,
        difficulty: Difficulty,
        subject_id: Option<String>,
        subject_name: Option<String>,
        topic_id: Option<String>,
        topic_name: Option<String>,
        tags: Vec<String>,
        pinned: bool,
    },
    DeleteItem {
        deleted_id: String,
        deleted_title: String,
    },
    CreateSubject {
        subject_id: String,
        subject_name: String,
        topic_id: Option<String>,
        topic_name: Option<String>,
    },
    RenameSubject {
        subject_id: String,
        old_name: String,
        name: String,
    },
    DeleteSubject {
        subject_id: String,
        name: String,
        deleted: bool,
    },
    RenameTopic {
        topic_id: String,
        subject_id: String,
        subject_name: String,
        old_name: String,
        name: String,
    },
    DeleteTopic {
        topic_id: String,
        subject_id: String,
        subject_name: String,
        name: String,
        deleted: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkConceptsResult {
    pub source_id: String,
    pub target_id: String,
    pub relation: LinkRelation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainerReadResult {
    pub detail: ExplainerDetail,
    pub html: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogMasteryResult {
    pub explainer_id: String,
    pub mastery_score: f64,
    #[serde(default)]
    pub misconceptions_recorded: usize,
    #[serde(default)]
    pub misconceptions_resolved: usize,
}

/// Numbers from one model call, for the host's diagnostics. Carries no text by construction.
#[derive(Debug, Clone, Default)]
pub struct InferenceSample {
    pub usage: Option<crate::client::StreamUsage>,
    pub timing: crate::client::StreamTiming,
    pub finish_reason: Option<String>,
    pub tool_calls: usize,
}

/// A turn that failed in a way worth counting. `turn_index` is the tool round it happened in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnFault {
    /// The stream to the model failed; `http_status` when oMLX answered with an error status.
    Stream { http_status: Option<u16> },
    MalformedToolJson,
    MaxTurns,
}

/// A blocked answer leak counted by the host without storing answer or prompt text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardBlockEvent {
    pub answer_source: &'static str,
    pub attempt_rung: usize,
    pub explicit_solution_request: bool,
}

/// Decoupled host boundary allowing `crates/tutor` to operate independently of
/// SQLite (`crates/db`) and the content sandbox (`crates/content`).
pub trait TutorHost: Send + Sync {
    fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>>;

    fn create_explainer(
        &self,
        req: CreateExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>>;

    fn patch_explainer(
        &self,
        req: PatchExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>>;

    fn create_quiz(
        &self,
        req: CreateQuizRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>>;

    fn create_flashcards(
        &self,
        req: CreateFlashcardsRequest,
    ) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>>;

    fn organize_library(
        &self,
        req: OrganizeLibraryRequest,
    ) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>>;

    fn link_concepts(
        &self,
        req: LinkConceptsRequest,
    ) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>>;

    fn search_library(
        &self,
        query: SearchQuery,
    ) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>>;

    fn get_explainer(
        &self,
        explainer_id: &str,
    ) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>>;

    fn log_mastery(
        &self,
        req: LogMasteryRequest,
    ) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>>;

    /// One model call finished. Hosts that keep diagnostics override this; it must not block.
    fn record_inference(&self, _sample: InferenceSample) {}

    /// A turn failed. Hosts that keep diagnostics override this; it must not block.
    fn record_turn_fault(&self, _fault: TurnFault, _turn_index: usize) {}

    /// Model-authored explainer HTML was sanitized (and saved, unless `tally.rejected`). Hosts
    /// that keep diagnostics override this; it must not block.
    fn record_sanitizer(&self, _tally: SanitizerTally) {}

    /// An answer-guard check blocked and rewrote a reply before display. Hosts that keep
    /// diagnostics override this; it must not block and never carries answer text.
    fn record_guard(&self, _event: GuardBlockEvent) {}

    /// The learner's saved profile, injected into every turn's system prompt. Hosts that persist
    /// it override this; the default says "none saved", which the prompt handles.
    fn get_learner_profile(&self) -> BoxFuture<'_, Result<Option<LearnerProfile>, String>> {
        Box::pin(async { Ok(None) })
    }

    /// Persist the profile and return what was saved. The default does not persist: it echoes
    /// the profile the request describes, so a host that has not wired storage still compiles
    /// and the model still gets an honest `ok`.
    fn save_learner_profile(
        &self,
        req: SaveLearnerProfileRequest,
    ) -> BoxFuture<'_, Result<LearnerProfile, String>> {
        Box::pin(async move { Ok(req.into_profile()) })
    }

    /// Layered skill registry (built-ins + any verified hot-loaded `skills/*.md` overlays).
    fn skill_registry(&self) -> SkillRegistry {
        SkillRegistry::builtin()
    }

    /// Persist a streamed `<stage>` session as a single `explainers/<id>/v<n>/index.html` page
    /// (source script + delta log + transcript — no sidecar files). Default is a no-op for hosts
    /// without persistent library storage.
    fn save_stage_session(
        &self,
        _req: SaveStageSessionRequest,
    ) -> BoxFuture<'_, Result<Option<ExplainerWriteResult>, TutorError>> {
        Box::pin(async { Ok(None) })
    }

    /// Load the active conversation's lesson arc, if one has been planned.
    fn load_arc(&self) -> BoxFuture<'_, Option<crate::arc::Arc>> {
        Box::pin(async { None })
    }

    /// Persist the active conversation's lesson arc.
    fn save_arc(&self, _arc: &crate::arc::Arc) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// Request to persist a live `<stage>` turn into a single-file `explainers/<id>/v<n>/index.html`.
#[derive(Debug, Clone)]
pub struct SaveStageSessionRequest {
    /// Target explainer id or slug when `<stage edit:ID>` was used.
    pub edit_target: Option<String>,
    pub stage_id: String,
    pub title: String,
    pub html: String,
    pub lang: String,
    pub summary: String,
}

pub const TOOL_MAKE: &str = "make";
pub const TOOL_PLAN: &str = "plan";
pub const TOOL_CREATE_EXPLAINER: &str = "create_explainer";
pub const TOOL_CREATE_FLASHCARDS: &str = "create_flashcards";
pub const TOOL_CREATE_QUIZ: &str = "create_quiz";
pub const TOOL_CREATE_SLIDESHOW: &str = "create_slideshow";
pub const TOOL_GET_EXPLAINER: &str = "get_explainer";
pub const TOOL_INSPECT_ATTACHMENT: &str = "inspect_attachment";
pub const TOOL_LINK_CONCEPTS: &str = "link_concepts";
pub const TOOL_LOAD_SKILL: &str = "load_skill";
pub const TOOL_LOG_MASTERY: &str = "log_mastery";
pub const TOOL_ORGANIZE_LIBRARY: &str = "organize_library";
pub const TOOL_PATCH_EXPLAINER: &str = "patch_explainer";
pub const TOOL_SAVE_LEARNER_PROFILE: &str = "save_learner_profile";
pub const TOOL_SEARCH_LIBRARY: &str = "search_library";

/// The tag every compiled slideshow carries alongside `ExplainerKind::Slideshow`.
pub const SLIDESHOW_TAG: &str = "slideshow";
/// The most slides one `create_slideshow` call compiles.
pub const MAX_SLIDES: usize = 40;

/// Return all 13 Didactum tutor tool definitions in deterministic alphabetical order
/// with canonical sorted JSON schema keys for maximum oMLX SSD KV prefix cache hits.
pub fn tutor_tool_definitions() -> Vec<ToolDefinition> {
    let builtin_playbooks: Vec<&str> = all_skills().iter().map(|s| s.id).collect();
    let load_skill_description = format!(
        "Load an on-demand playbook or craft guide into this turn as a tool result (preserves KV cache). Pass \"list\" to enumerate every registered playbook, hot skill, and alias. Built-in playbooks: {}.",
        builtin_playbooks.join(", ")
    );
    let mut defs = vec![
        ToolDefinition::function_ordered(
            TOOL_CREATE_EXPLAINER,
            "Create a new self-contained offline interactive HTML explainer, lesson, or cheatsheet in the Didactum library.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["title", "summary", "html"],
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Clear, descriptive explainer title."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Concise 1-2 sentence summary of what the learner will master."
                    },
                    "difficulty": {
                        "type": "string",
                        "enum": ["introductory", "intermediate", "advanced"],
                        "description": "Pedagogical depth level."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["lesson", "explainer", "cheatsheet", "quiz", "flashcards"],
                        "description": "Artifact kind; defaults to explainer."
                    },
                    "subject": {
                        "type": "string",
                        "description": "Subject name from the existing Subject -> Topic library tree (or a new broad discipline)."
                    },
                    "topic": {
                        "type": "string",
                        "description": "Topic name nested under the subject."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Up to 20 short topical tags."
                    },
                    "slug": {
                        "type": "string",
                        "description": "Optional URL-safe lowercase slug; auto-generated from title if omitted."
                    },
                    "version_note": {
                        "type": "string",
                        "description": "Short changelog note for version 1."
                    },
                    "html": {
                        "type": "string",
                        "description": "Complete self-contained offline HTML document (no external CDNs, links, scripts, or iframes). May use inline <style>, <script>, <svg>, <canvas>, and <didactum-quiz>/<didactum-flashcards>/<didactum-stepper>/<didactum-plot>/<didactum-kinetic>/<didactum-stack>/<didactum-lab>/<didactum-deck>."
                    }
                }
            }),
            &[
                "title",
                "summary",
                "difficulty",
                "kind",
                "subject",
                "topic",
                "tags",
                "slug",
                "version_note",
                "html",
            ],
        ),
        ToolDefinition::function_ordered(
            TOOL_CREATE_FLASHCARDS,
            "Persist SM-2 spaced-repetition flashcards to the library, optionally compiling an interactive offline <didactum-flashcards> study deck.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["cards"],
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Title for a standalone flashcard deck."
                    },
                    "subject": {
                        "type": "string",
                        "description": "Subject name for a new flashcard deck."
                    },
                    "topic": {
                        "type": "string",
                        "description": "Topic name for a new flashcard deck."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "slug": {
                        "type": "string",
                        "description": "Optional slug if creating a standalone flashcard deck."
                    },
                    "explainer_id": {
                        "type": "string",
                        "description": "Existing explainer ID to attach these flashcards to."
                    },
                    "create_deck_explainer": {
                        "type": "boolean",
                        "description": "When true (or when explainer_id is omitted), also compile an offline <didactum-flashcards> deck explainer."
                    },
                    "cards": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["front", "back"],
                            "properties": {
                                "front": { "type": "string", "description": "Active-recall prompt or question." },
                                "back": { "type": "string", "description": "Concise answer or explanation." },
                                "hint": { "type": "string", "description": "Optional subtle nudge before revealing the answer." }
                            }
                        },
                        "description": "List of SM-2 flashcards to create."
                    }
                }
            }),
            &[
                "title",
                "subject",
                "topic",
                "tags",
                "slug",
                "explainer_id",
                "create_deck_explainer",
                "cards",
            ],
        ),
        ToolDefinition::function_ordered(
            TOOL_CREATE_QUIZ,
            "Compile and save an interactive offline mastery quiz using <didactum-quiz> with explanations and concept tags.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["title", "questions"],
                "properties": {
                    "title": { "type": "string" },
                    "summary": { "type": "string" },
                    "difficulty": {
                        "type": "string",
                        "enum": ["introductory", "intermediate", "advanced"]
                    },
                    "subject": { "type": "string" },
                    "topic": { "type": "string" },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "slug": { "type": "string" },
                    "source_explainer_id": {
                        "type": "string",
                        "description": "Optional source explainer ID this quiz assesses."
                    },
                    "questions": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["prompt", "choices", "correct_index", "explanation"],
                            "properties": {
                                "concept": {
                                    "type": "string",
                                    "description": "Short concept label tested by this question."
                                },
                                "prompt": {
                                    "type": "string",
                                    "description": "Question stem."
                                },
                                "choices": {
                                    "type": "array",
                                    "minItems": 2,
                                    "items": { "type": "string" },
                                    "description": "Multiple-choice options."
                                },
                                "correct_index": {
                                    "type": "integer",
                                    "minimum": 0,
                                    "description": "0-based index of the correct choice."
                                },
                                "explanation": {
                                    "type": "string",
                                    "description": "Clear explanation shown after answering."
                                }
                            }
                        }
                    }
                }
            }),
            &[
                "title",
                "summary",
                "difficulty",
                "subject",
                "topic",
                "tags",
                "slug",
                "source_explainer_id",
                "questions",
            ],
        ),
        ToolDefinition::function_ordered(
            TOOL_CREATE_SLIDESHOW,
            "Compile structured slides into a verified, offline, 16:9 interactive <didactum-deck> slideshow (manual builds, speaker notes, overview grid, inline SVG diagrams, embedded quizzes) and save it to the library.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["title", "slides"],
                "properties": {
                    "title": { "type": "string" },
                    "summary": { "type": "string" },
                    "difficulty": {
                        "type": "string",
                        "enum": ["introductory", "intermediate", "advanced"]
                    },
                    "theme": { "type": "string", "enum": DECK_THEMES, "description": "Deck palette; omit to follow the learner's theme." },
                    "subject": { "type": "string" },
                    "topic": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "slug": { "type": "string" },
                    "slides": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_SLIDES,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["title"],
                            "properties": {
                                "id": { "type": "string", "description": "Stable kebab-case slide id, used to patch this slide later." },
                                "layout": { "type": "string", "enum": SLIDE_LAYOUTS },
                                "eyebrow": { "type": "string", "description": "Optional small kicker above the title." },
                                "title": { "type": "string", "description": "The slide's headline: up to 8 words." },
                                "bodyHtml": { "type": "string", "description": "Optional short HTML body: <p>, <ul>, <strong>, <span class=\"math\">. At most 3 short cues." },
                                "builds": { "type": "array", "items": { "type": "string" }, "description": "Cues revealed one per advance, in order." },
                                "visualSvg": { "type": "string", "description": "Optional inline <svg viewBox=...> diagram: the slide's dominant visual." },
                                "quiz": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": ["q", "options", "answer"],
                                    "properties": {
                                        "concept": { "type": "string" },
                                        "q": { "type": "string" },
                                        "options": { "type": "array", "minItems": 2, "items": { "type": "string" } },
                                        "answer": { "type": "integer", "minimum": 0, "description": "0-based index of the correct option." },
                                        "explanation": { "type": "string" }
                                    }
                                },
                                "notes": { "type": "string", "description": "Speaker or study notes (N key)." }
                            }
                        }
                    }
                }
            }),
            &[
                "title",
                "summary",
                "difficulty",
                "theme",
                "subject",
                "topic",
                "tags",
                "slug",
                "slides",
            ],
        ),
        ToolDefinition::function(
            TOOL_GET_EXPLAINER,
            "Inspect an existing explainer's metadata, links, flashcards, and HTML before patching or building on it.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["explainer_id"],
                "properties": {
                    "explainer_id": {
                        "type": "string",
                        "description": "Explainer ID or slug to inspect."
                    }
                }
            }),
        ),
        ToolDefinition::function(
            TOOL_INSPECT_ATTACHMENT,
            "Read more of a file the learner attached this turn: a page range of a PDF, or lines matching a query. Use it when the inline excerpt is cut off or you need an exact quote.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": [],
                "properties": {
                    "filename": { "type": "string", "description": "Attachment name; defaults to the first attachment." },
                    "page_from": { "type": "integer", "minimum": 1 },
                    "page_to": { "type": "integer", "minimum": 1 },
                    "query": { "type": "string", "description": "Return the lines that contain this text, with context." }
                }
            }),
        ),
        ToolDefinition::function(
            TOOL_LINK_CONCEPTS,
            "Create a directed pedagogical relationship between two explainers in the knowledge graph.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["source_id", "target_id", "relation"],
                "properties": {
                    "relation": {
                        "type": "string",
                        "enum": ["prerequisite", "related", "next_step", "deep_dive"],
                        "description": "Pedagogical edge type from source_id to target_id."
                    },
                    "source_id": { "type": "string" },
                    "target_id": { "type": "string" }
                }
            }),
        ),
        ToolDefinition::function(
            TOOL_LOAD_SKILL,
            load_skill_description,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["skill_id"],
                "properties": {
                    "skill_id": {
                        "type": "string",
                        "description": "Playbook or skill id, alias, hot-loaded skill id, or \"list\" to enumerate every registered skill."
                    }
                }
            }),
        ),
        ToolDefinition::function(
            TOOL_LOG_MASTERY,
            "Record updated learner mastery (0.0 to 1.0) and missed concepts for an explainer.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["explainer_id", "mastery_score"],
                "properties": {
                    "explainer_id": { "type": "string" },
                    "mastery_score": {
                        "type": "number",
                        "minimum": 0.0,
                        "maximum": 1.0,
                        "description": "Mastery score between 0.0 (unfamiliar) and 1.0 (mastered)."
                    },
                    "misconceptions": {
                        "type": "array",
                        "description": "Wrong beliefs the learner showed, each with the correction that fixed it. Stored and raised again on later turns.",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["concept", "wrong_belief", "correction"],
                            "properties": {
                                "concept": { "type": "string" },
                                "correction": { "type": "string" },
                                "wrong_belief": { "type": "string" }
                            }
                        }
                    },
                    "missed_concepts": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "notes": { "type": "string" },
                    "resolved_misconceptions": {
                        "type": "array",
                        "description": "Open misconception IDs or concept names the learner just repaired accurately.",
                        "items": { "type": "string" }
                    }
                }
            }),
        ),
        ToolDefinition::function(
            TOOL_ORGANIZE_LIBRARY,
            "Manage the learner's entire library: list subjects/topics/items, update an item's title/kind/difficulty/summary/subject/topic/tags/pinned, delete an item, and create/rename/delete subjects and topics.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": [],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "list",
                            "update_item",
                            "delete_item",
                            "create_subject",
                            "rename_subject",
                            "delete_subject",
                            "rename_topic",
                            "delete_topic"
                        ],
                        "description": "Library management action; defaults to \"update_item\" when omitted."
                    },
                    "difficulty": {
                        "type": "string",
                        "enum": ["introductory", "intermediate", "advanced"],
                        "description": "Updated pedagogical depth for update_item."
                    },
                    "explainer_id": {
                        "type": "string",
                        "description": "ID or slug of the library item (required for update_item and delete_item)."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["lesson", "quiz", "flashcards", "explainer", "cheatsheet"],
                        "description": "Filter by kind on list, or reclassify item kind on update_item."
                    },
                    "new_name": {
                        "type": "string",
                        "description": "New name for rename_subject or rename_topic."
                    },
                    "pinned": {
                        "type": "boolean",
                        "description": "Pin or unpin the item on update_item."
                    },
                    "subject": {
                        "type": "string",
                        "description": "Subject name, id, or slug; pass \"\" on update_item to unfile from its subject."
                    },
                    "subject_color": {
                        "type": "string",
                        "description": "Hex color for create_subject or when assigning a subject on update_item."
                    },
                    "subject_icon": {
                        "type": "string",
                        "description": "Icon name for create_subject or when assigning a subject on update_item."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Updated summary for update_item."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Updated tags list for update_item."
                    },
                    "title": {
                        "type": "string",
                        "description": "Updated title for update_item."
                    },
                    "topic": {
                        "type": "string",
                        "description": "Topic name, id, or slug; pass \"\" on update_item to clear its topic."
                    }
                }
            }),
        ),
        ToolDefinition::function_ordered(
            TOOL_PATCH_EXPLAINER,
            "Publish a new version of an existing explainer with updated offline HTML and optional metadata. For a slideshow, send slide_id + slide_html instead of html to replace just that slide.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["explainer_id", "version_note"],
                "properties": {
                    "explainer_id": { "type": "string" },
                    "version_note": {
                        "type": "string",
                        "description": "Short summary of what changed in this version."
                    },
                    "title": { "type": "string" },
                    "summary": { "type": "string" },
                    "difficulty": {
                        "type": "string",
                        "enum": ["introductory", "intermediate", "advanced"]
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "slide_id": {
                        "type": "string",
                        "description": "data-slide-id of the one slide to replace in a <didactum-deck>."
                    },
                    "slide_html": {
                        "type": "string",
                        "description": "One complete replacement <didactum-slide> element for slide_id."
                    },
                    "html": {
                        "type": "string",
                        "description": "Complete updated self-contained offline HTML document."
                    }
                }
            }),
            &[
                "explainer_id",
                "version_note",
                "title",
                "summary",
                "difficulty",
                "tags",
                "slide_id",
                "slide_html",
                "html",
            ],
        ),
        ToolDefinition::function_ordered(
            TOOL_SAVE_LEARNER_PROFILE,
            "Save the learner's profile (who they are, where they live, what they will use answers for, plus optional preferences and active syllabus exam_date) so every later answer is personal. Call once after the SETUP questions are answered, and again when the learner changes a setting or shares an exam target date.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["who", "location", "use_case"],
                "properties": {
                    "who": { "type": "string", "description": "Who the learner is, e.g. \"nursing student, 20, Dallas\"." },
                    "location": { "type": "string", "description": "City and region where the learner lives." },
                    "use_case": { "type": "string", "description": "What the learner will use the answers for." },
                    "level": { "type": "string", "description": "e.g. beginner, intermediate, advanced." },
                    "answer_length": { "type": "string", "description": "Chat answer length, e.g. \"short, 5 lines max\"." },
                    "hates": { "type": "string", "description": "What the learner dislikes in answers." },
                    "language": { "type": "string", "description": "Language to answer in." },
                    "exam_date": { "type": "string", "description": "Optional exam target date in YYYY-MM-DD format (or \"\" to clear) for the active syllabus." }
                }
            }),
            &[
                "who",
                "location",
                "use_case",
                "level",
                "answer_length",
                "hates",
                "language",
                "exam_date",
            ],
        ),
        ToolDefinition::function(
            TOOL_SEARCH_LIBRARY,
            "Search the local Didactum library across explainers, flashcards, past messages, and ingested attachments.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "due_only": { "type": "boolean" },
                    "kind": {
                        "type": "string",
                        "enum": ["lesson", "quiz", "flashcards", "explainer", "cheatsheet"]
                    },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                    "max_mastery": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
                    "pinned_only": { "type": "boolean" },
                    "query": {
                        "type": "string",
                        "description": "Full-text search query (may be empty \"\" when filtering by subject, topic, kind, tag, pinned_only, due_only, or max_mastery)."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["all", "explainers", "flashcards", "messages", "attachments"]
                    },
                    "subject": { "type": "string" },
                    "tag": { "type": "string" },
                    "topic": { "type": "string" }
                }
            }),
        ),
    ];

    defs.sort_by(|a, b| a.function.name.cmp(&b.function.name));
    defs
}

/// Page chrome shared by the generated quiz and flashcard pages. Only `var(--dk-*)` colours,
/// each with the Chalkboard Dark value as fallback, so the page follows the learner's theme
/// (kit.css defines both). The interactive parts are the Study Kit elements: `kit.js` renders
/// them in the app and in standalone exports alike, so no script is inlined here.
const KIT_PAGE_CSS: &str = r#"
  :root { color-scheme: dark light; }
  .dk-page { max-width: 46rem; margin: 0 auto; }
  .dk-hero {
    position: relative;
    overflow: hidden;
    margin-bottom: 1.4rem;
    padding: 1.5rem 1.6rem;
    border: 1px solid var(--dk-line, #3a4f46);
    border-radius: 18px;
    background: linear-gradient(135deg, var(--dk-surface, #1d312a), var(--dk-bg, #15251f));
    color: var(--dk-fg, #f5f1e8);
  }
  .dk-hero::after {
    content: '';
    position: absolute;
    right: -12%;
    bottom: -70%;
    width: 55%;
    aspect-ratio: 1;
    border-radius: 50%;
    background: radial-gradient(closest-side, var(--dk-accent, #f7d16c), transparent);
    opacity: 0.16;
    pointer-events: none;
  }
  .dk-badge {
    display: inline-block;
    margin-bottom: 0.6rem;
    padding: 0.15rem 0.7rem;
    border: 1px solid var(--dk-accent, #f7d16c);
    border-radius: 99px;
    color: var(--dk-accent, #f7d16c);
    font-size: 0.75rem;
    letter-spacing: 0.08em;
    text-transform: uppercase;
  }
  .dk-hero h1 { margin: 0 0 0.3rem; font-size: 1.7rem; color: var(--dk-fg, #f5f1e8); }
  .dk-hero p { margin: 0; color: var(--dk-muted, #bcc7bd); }
  .dk-tip { margin: 1rem 0 0; text-align: center; color: var(--dk-muted, #bcc7bd); font-size: 0.9rem; }
"#;

/// The words a compiled quiz, deck, notebook, test or cheatsheet page says around its elements.
struct KitPageText {
    quiz: &'static str,
    cards: &'static str, // {n}
    flip: &'static str,
    keys: &'static str,
    levels: [&'static str; 3], // introductory, intermediate, advanced
    notebook: &'static str,
    test: &'static str,
    cheatsheet: &'static str,
    worked_example: &'static str,
    your_turn: &'static str,
}

fn kit_page_text(locale: Locale) -> KitPageText {
    let t = |quiz, cards, flip, keys, levels, notebook, test, cheatsheet, worked_example, your_turn| KitPageText {
        quiz,
        cards,
        flip,
        keys,
        levels,
        notebook,
        test,
        cheatsheet,
        worked_example,
        your_turn,
    };
    match locale.code {
        "es" => t("Cuestionario", "{n} tarjetas", "Voltea cada tarjeta y valora qué tan bien la sabías.", "Espacio voltea la tarjeta · 1 Otra vez · 2 Difícil · 3 Bien · 4 Fácil", ["introductorio", "intermedio", "avanzado"], "Cuaderno", "Examen", "Hoja de referencia", "Ejemplo resuelto", "Tu turno"),
        "zh-Hans" => t("测验", "{n} 张卡片", "翻开每张卡片，然后评价你掌握得如何。", "空格键翻卡 · 1 重来 · 2 困难 · 3 良好 · 4 简单", ["入门", "中级", "高级"], "笔记本", "测验卷", "速查表", "例题解析", "轮到你了"),
        "hi" => t("क्विज़", "{n} कार्ड", "हर कार्ड पलटें, फिर बताएँ कि आप उसे कितनी अच्छी तरह जानते थे।", "स्पेस से कार्ड पलटें · 1 फिर से · 2 कठिन · 3 अच्छा · 4 आसान", ["प्रारंभिक", "मध्यम", "उन्नत"], "नोटबुक", "परीक्षा", "चीटशीट", "हल किया उदाहरण", "आपकी बारी"),
        "ar" => t("اختبار", "عدد البطاقات: {n}", "اقلب كل بطاقة، ثم قيّم مدى معرفتك بها.", "مفتاح المسافة يقلب البطاقة · 1 مرة أخرى · 2 صعب · 3 جيد · 4 سهل", ["تمهيدي", "متوسط", "متقدم"], "دفتر ملاحظات", "اختبار شامل", "ورقة مرجعية", "مثال محلول", "دورك الآن"),
        "fr" => t("Quiz", "{n} cartes", "Retournez chaque carte, puis évaluez à quel point vous la connaissiez.", "Espace retourne la carte · 1 À revoir · 2 Difficile · 3 Bien · 4 Facile", ["introductif", "intermédiaire", "avancé"], "Cahier", "Contrôle", "Fiche mémo", "Exemple guidé", "À vous"),
        "pt" => t("Quiz", "{n} cartões", "Vire cada cartão e avalie o quanto você sabia.", "Espaço vira o cartão · 1 De novo · 2 Difícil · 3 Bom · 4 Fácil", ["introdutório", "intermediário", "avançado"], "Caderno", "Prova", "Folha de resumo", "Exemplo resolvido", "Sua vez"),
        "de" => t("Quiz", "{n} Karten", "Dreh jede Karte um und bewerte, wie gut du sie wusstest.", "Leertaste dreht die Karte · 1 Nochmal · 2 Schwer · 3 Gut · 4 Leicht", ["Einstieg", "Mittelstufe", "Fortgeschritten"], "Arbeitsheft", "Prüfung", "Spickzettel", "Beispiel", "Du bist dran"),
        "ja" => t("クイズ", "カード {n} 枚", "カードをめくって、どれだけ覚えていたかを評価しましょう。", "スペースキーでめくる · 1 もう一度 · 2 難しい · 3 普通 · 4 簡単", ["入門", "中級", "上級"], "ノートブック", "テスト", "チートシート", "例題", "やってみよう"),
        "ko" => t("퀴즈", "카드 {n}장", "카드를 뒤집어 보고 얼마나 잘 알았는지 평가하세요.", "스페이스로 카드 뒤집기 · 1 다시 · 2 어려움 · 3 보통 · 4 쉬움", ["입문", "중급", "고급"], "노트북", "시험", "요약 시트", "풀이 예제", "직접 해보기"),
        "ru" => t("Тест", "Карточек: {n}", "Переверните каждую карточку и оцените, насколько хорошо вы её знали.", "Пробел переворачивает карточку · 1 Снова · 2 Трудно · 3 Хорошо · 4 Легко", ["вводный", "средний", "продвинутый"], "Тетрадь", "Контрольная", "Шпаргалка", "Разобранный пример", "Твоя очередь"),
        "id" => t("Kuis", "{n} kartu", "Balik setiap kartu, lalu nilai seberapa baik Anda mengingatnya.", "Spasi membalik kartu · 1 Ulang · 2 Sulit · 3 Baik · 4 Mudah", ["pengantar", "menengah", "lanjutan"], "Buku catatan", "Ujian", "Ringkasan", "Contoh soal", "Giliran Anda"),
        _ => t("Quiz", "{n} cards", "Flip each card, then rate how well you knew it.", "Space flips the card · 1 Again · 2 Hard · 3 Good · 4 Easy", ["introductory", "intermediate", "advanced"], "Notebook", "Test", "Cheatsheet", "Worked example", "Your turn"),
    }
}

fn source_json_script<T: Serialize>(value: &T) -> String {
    let raw = serde_json::to_string(value).unwrap_or_else(|_| "[]".to_string());
    format!(
        "<script type=\"application/json\" id=\"dk-source\">{}</script>",
        escape_script_json(&raw)
    )
}

/// One cell of a compiled notebook (`text`, `worked`, `try`, `plot`, `check`, `code`, `explain`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotebookCell {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", alias = "kind", default)]
    pub cell_type: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub answer: Option<String>,
    #[serde(default)]
    pub tolerance: Option<f64>,
    #[serde(default)]
    pub hint: Option<String>,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub why: Option<String>,
    #[serde(rename = "fn", alias = "formula", default)]
    pub expr: Option<String>,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
}

/// One question of a compiled exam test (`choice`, `multi`, `numeric`, `short`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestQuestion {
    #[serde(rename = "type", alias = "kind", default)]
    pub question_type: Option<String>,
    #[serde(default)]
    pub concept: Option<String>,
    #[serde(alias = "q", alias = "question", default)]
    pub prompt: String,
    #[serde(alias = "options", default)]
    pub choices: Vec<String>,
    #[serde(alias = "correctIndex", alias = "answerIndex", default)]
    pub correct_index: Option<usize>,
    #[serde(alias = "correctIndices", default)]
    pub correct_indices: Vec<usize>,
    #[serde(default)]
    pub answer: Option<String>,
    #[serde(default)]
    pub tolerance: Option<f64>,
    #[serde(default)]
    pub explanation: Option<String>,
    #[serde(default)]
    pub points: Option<u32>,
}

/// One term/rule entry in a compiled cheatsheet section.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CheatItem {
    #[serde(default)]
    pub term: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub trap: Option<String>,
}

/// One themed section of a compiled one-page cheatsheet.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CheatSection {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub items: Vec<CheatItem>,
}

const NOTEBOOK_PAGE_CSS: &str = r#"
  .dk-cell { margin-block: 1.25rem; }
  .dk-cell h2 { margin-block: 0 0.5rem; font-size: 1.2rem; }
  .dk-cell-label { margin-block: 0 0.35rem; font-size: 0.78rem; font-weight: 600; letter-spacing: 0.06em; text-transform: uppercase; color: var(--dk-accent, #f7d16c); }
  .dk-code-notes { margin-block: 0.65rem 0; padding-inline-start: 1.35rem; color: var(--dk-muted, #bcc7bd); }
  .dk-code-notes li { margin-block: 0.25rem; }
"#;

const CHEATSHEET_PAGE_CSS: &str = r#"
  .dk-sheet {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 1rem;
    align-items: start;
  }
  .dk-sheet-section {
    padding-block: 0.9rem;
    padding-inline: 1rem;
    border: 1px solid var(--dk-line, #3a4f46);
    border-radius: var(--dk-radius, 12px);
    background: var(--dk-surface, #1d312a);
    break-inside: avoid;
    page-break-inside: avoid;
  }
  .dk-sheet-section h2 {
    margin-block: 0 0.6rem;
    padding-block-end: 0.35rem;
    border-block-end: 1px solid var(--dk-line, #3a4f46);
    font-size: 1.05rem;
  }
  .dk-sheet-section dl { margin: 0; }
  .dk-sheet-item {
    margin-block: 0.55rem 0;
    break-inside: avoid;
    page-break-inside: avoid;
  }
  .dk-sheet-item:first-child { margin-block-start: 0; }
  .dk-sheet-item dt { font-weight: 700; color: var(--dk-fg, #f5f1e8); }
  .dk-sheet-item dd { margin-inline-start: 0; margin-block: 0.15rem 0; color: var(--dk-muted, #bcc7bd); }
  .dk-sheet-item dd.dk-trap {
    margin-block-start: 0.3rem;
    padding-inline-start: 0.55rem;
    border-inline-start: 3px solid var(--dk-bad, #f7b3a2);
    color: var(--dk-bad, #f7b3a2);
    font-size: 0.92em;
  }
  @media (max-width: 640px) {
    .dk-sheet { grid-template-columns: minmax(0, 1fr); }
  }
  @media print {
    @page { size: auto; margin: 10mm; }
    :root, :root[data-theme='dark'], :root[data-theme='light'] {
      --dk-bg: #ffffff;
      --dk-surface: #ffffff;
      --dk-fg: #111111;
      --dk-muted: #333333;
      --dk-accent: #111111;
      --dk-line: #cccccc;
      --dk-bad: #7f1d1d;
    }
    body { padding: 0; font-size: 9pt; line-height: 1.32; background: #ffffff; color: #111111; }
    .dk-page { max-width: none; }
    .dk-hero { margin-block-end: 0.65rem; padding-block: 0.55rem; padding-inline: 0.75rem; border-radius: 6px; background: #ffffff; }
    .dk-hero::after { display: none; }
    .dk-hero h1 { font-size: 13pt; }
    .dk-sheet { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 0.55rem; }
    .dk-sheet-section { padding-block: 0.5rem; padding-inline: 0.65rem; border-radius: 6px; break-inside: avoid; }
    .dk-sheet-item { break-inside: avoid; }
  }
"#;

/// Compile a structured notebook (worked examples, faded tries, plots, checks, code, scratchpads)
/// into a themed offline page built strictly from Study Kit elements.
pub fn compile_notebook_html(
    title: &str,
    summary: &str,
    cells: &[NotebookCell],
    locale: Locale,
) -> String {
    let labels = kit_page_text(locale);
    let esc_title = escape_html(title);
    let esc_summary = escape_html(summary);
    let mut body = format!(
        "<style>{NOTEBOOK_PAGE_CSS}</style>\n<header class=\"dk-hero\">\n<span class=\"dk-badge\">{}</span>\n<h1>{esc_title}</h1>\n",
        escape_html(labels.notebook)
    );
    if !summary.trim().is_empty() {
        body.push_str(&format!("<p>{esc_summary}</p>\n"));
    }
    body.push_str("</header>\n");

    for (idx, cell) in cells.iter().enumerate() {
        let cell_id = if cell.id.trim().is_empty() {
            format!("cell-{}", idx + 1)
        } else {
            cell.id.trim().to_string()
        };
        body.push_str(&format!("<section class=\"dk-cell\" id=\"{}\">\n", escape_html(&cell_id)));
        match cell.cell_type.trim().to_ascii_lowercase().as_str() {
            "worked" => {
                let heading = if cell.text.trim().is_empty() {
                    labels.worked_example
                } else {
                    cell.text.trim()
                };
                body.push_str(&format!(
                    "<p class=\"dk-cell-label\">{}</p>\n<h2>{}</h2>\n",
                    escape_html(labels.worked_example),
                    escape_html(heading)
                ));
                if !cell.steps.is_empty() {
                    body.push_str("<didactum-stepper>\n");
                    for (s_idx, step) in cell.steps.iter().enumerate() {
                        body.push_str(&format!(
                            "<section data-title=\"{}\"><p>{}</p></section>\n",
                            escape_html(&format!("{} {}", labels.worked_example, s_idx + 1)),
                            escape_html(step)
                        ));
                    }
                    body.push_str("</didactum-stepper>\n");
                }
            }
            "try" => {
                body.push_str(&format!(
                    "<p class=\"dk-cell-label\">{}</p>\n",
                    escape_html(labels.your_turn)
                ));
                let mut attrs = format!(
                    " data-answer=\"{}\"",
                    escape_html(cell.answer.as_deref().unwrap_or(""))
                );
                if let Some(tol) = cell.tolerance.filter(|t| t.is_finite() && *t >= 0.0) {
                    attrs.push_str(&format!(" data-tolerance=\"{tol}\""));
                }
                if let Some(hint) = cell.hint.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
                    attrs.push_str(&format!(" data-hint=\"{}\"", escape_html(hint)));
                }
                if let Some(why) = cell.why.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
                    attrs.push_str(&format!(" data-explanation=\"{}\"", escape_html(why)));
                }
                body.push_str(&format!(
                    "<didactum-solve{attrs}><p>{}</p></didactum-solve>\n",
                    escape_html(&cell.text)
                ));
            }
            "plot" => {
                if !cell.text.trim().is_empty() {
                    body.push_str(&format!("<p>{}</p>\n", escape_html(cell.text.trim())));
                }
                let mut attrs = format!(
                    " data-fn=\"{}\"",
                    escape_html(cell.expr.as_deref().unwrap_or("x"))
                );
                if let Some(params) = &cell.params {
                    if let Ok(raw) = serde_json::to_string(params) {
                        attrs.push_str(&format!(" data-params=\"{}\"", escape_html(&raw)));
                    }
                }
                body.push_str(&format!("<didactum-plot{attrs}></didactum-plot>\n"));
            }
            "check" => {
                let choices = if cell.choices.len() >= 2 {
                    cell.choices.clone()
                } else {
                    vec!["Yes".to_string(), "No".to_string()]
                };
                let parsed_idx = cell
                    .answer
                    .as_deref()
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .unwrap_or(0)
                    .min(choices.len() - 1);
                let q = quiz::QuizQuestion {
                    q: cell.text.clone(),
                    options: choices,
                    answer: parsed_idx,
                    explanation: cell.why.clone().unwrap_or_default(),
                    concept: String::new(),
                };
                body.push_str(&format!(
                    "<didactum-quiz>\n{}\n</didactum-quiz>\n",
                    quiz::quiz_json_script(&[q])
                ));
            }
            "code" => {
                if !cell.text.trim().is_empty() {
                    body.push_str(&format!("<h2>{}</h2>\n", escape_html(cell.text.trim())));
                }
                let lang_attr = cell
                    .lang
                    .as_deref()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(|l| format!(" data-lang=\"{}\"", escape_html(l)))
                    .unwrap_or_default();
                body.push_str(&format!(
                    "<pre><code{lang_attr}>{}</code></pre>\n",
                    escape_html(cell.code.as_deref().unwrap_or(""))
                ));
                if !cell.steps.is_empty() {
                    body.push_str("<ol class=\"dk-code-notes\">\n");
                    for note in &cell.steps {
                        body.push_str(&format!("<li>{}</li>\n", escape_html(note)));
                    }
                    body.push_str("</ol>\n");
                }
            }
            "explain" => {
                if !cell.text.trim().is_empty() {
                    body.push_str(&format!("<p>{}</p>\n", escape_html(cell.text.trim())));
                }
                body.push_str(&format!(
                    "<didactum-scratchpad data-prompt=\"{}\"></didactum-scratchpad>\n",
                    escape_html(&cell.text)
                ));
            }
            _ => {
                let text = sanitize_fragment(&cell.text).html;
                for para in text.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
                    let lc = para.to_ascii_lowercase();
                    if lc.starts_with("<p")
                        || lc.starts_with("<ul")
                        || lc.starts_with("<ol")
                        || lc.starts_with("<blockquote")
                        || lc.starts_with("<h")
                    {
                        body.push_str(para);
                        body.push('\n');
                    } else {
                        body.push_str(&format!("<p>{para}</p>\n"));
                    }
                }
            }
        }
        body.push_str("</section>\n");
    }

    body.push_str(&source_json_script(&json!({
        "title": title,
        "summary": summary,
        "cells": cells,
    })));
    kit_page(title, &body, locale)
}

/// Compile an exam-condition test into a themed offline page holding `<didactum-test>`.
pub fn compile_test_html(
    title: &str,
    summary: &str,
    minutes: Option<u32>,
    questions: &[TestQuestion],
    locale: Locale,
) -> String {
    let labels = kit_page_text(locale);
    let esc_title = escape_html(title);
    let esc_summary = escape_html(summary);
    let minutes_attr = minutes
        .filter(|m| *m > 0)
        .map(|m| format!(" data-minutes=\"{m}\""))
        .unwrap_or_default();
    let badge = match minutes.filter(|m| *m > 0) {
        Some(m) => format!("{} · {m} min", escape_html(labels.test)),
        None => escape_html(labels.test),
    };
    let q_items: Vec<Value> = questions
        .iter()
        .map(|q| {
            let mut obj = serde_json::Map::new();
            let qtype = q
                .question_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("choice");
            obj.insert("type".to_string(), Value::String(qtype.to_string()));
            if let Some(concept) = q.concept.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("concept".to_string(), Value::String(concept.to_string()));
            }
            obj.insert("prompt".to_string(), Value::String(q.prompt.clone()));
            if !q.choices.is_empty() {
                obj.insert(
                    "choices".to_string(),
                    Value::Array(q.choices.iter().cloned().map(Value::String).collect()),
                );
            }
            if let Some(idx) = q.correct_index {
                obj.insert("correct_index".to_string(), json!(idx));
            }
            if !q.correct_indices.is_empty() {
                obj.insert("correct_indices".to_string(), json!(q.correct_indices));
            }
            if let Some(ans) = q.answer.as_deref() {
                obj.insert("answer".to_string(), Value::String(ans.to_string()));
            }
            if let Some(tol) = q.tolerance.filter(|t| t.is_finite() && *t >= 0.0) {
                obj.insert("tolerance".to_string(), json!(tol));
            }
            if let Some(exp) = q.explanation.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("explanation".to_string(), Value::String(exp.to_string()));
            }
            if let Some(pts) = q.points.filter(|p| *p > 0) {
                obj.insert("points".to_string(), json!(pts));
            }
            Value::Object(obj)
        })
        .collect();
    let mut body = format!(
        "<header class=\"dk-hero\">\n<span class=\"dk-badge\">{badge}</span>\n<h1>{esc_title}</h1>\n"
    );
    if !summary.trim().is_empty() {
        body.push_str(&format!("<p>{esc_summary}</p>\n"));
    }
    body.push_str("</header>\n");
    body.push_str(&format!(
        "<didactum-test data-title=\"{esc_title}\"{minutes_attr}>\n{}\n</didactum-test>\n",
        quiz::json_script(&q_items)
    ));
    body.push_str(&source_json_script(&json!({
        "title": title,
        "summary": summary,
        "minutes": minutes,
        "questions": questions,
    })));
    kit_page(title, &body, locale)
}

/// Compile a one-page printable two-column cheatsheet into a themed offline page.
pub fn compile_cheatsheet_html(
    title: &str,
    summary: &str,
    sections: &[CheatSection],
    locale: Locale,
) -> String {
    let labels = kit_page_text(locale);
    let esc_title = escape_html(title);
    let esc_summary = escape_html(summary);
    let mut body = format!(
        "<style>{CHEATSHEET_PAGE_CSS}</style>\n<header class=\"dk-hero\">\n<span class=\"dk-badge\">{}</span>\n<h1>{esc_title}</h1>\n",
        escape_html(labels.cheatsheet)
    );
    if !summary.trim().is_empty() {
        body.push_str(&format!("<p>{esc_summary}</p>\n"));
    }
    body.push_str("</header>\n<section class=\"dk-sheet\">\n");
    for section in sections {
        body.push_str("<article class=\"dk-sheet-section\">\n");
        body.push_str(&format!("<h2>{}</h2>\n<dl>\n", escape_html(&section.title)));
        for item in &section.items {
            body.push_str("<div class=\"dk-sheet-item\">\n");
            body.push_str(&format!("<dt>{}</dt>\n", escape_html(&item.term)));
            body.push_str(&format!("<dd>{}</dd>\n", escape_html(&item.text)));
            if let Some(trap) = item.trap.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                body.push_str(&format!("<dd class=\"dk-trap\">{}</dd>\n", escape_html(trap)));
            }
            body.push_str("</div>\n");
        }
        body.push_str("</dl>\n</article>\n");
    }
    body.push_str("</section>\n");
    body.push_str(&source_json_script(&json!({
        "title": title,
        "summary": summary,
        "sections": sections,
    })));
    kit_page(title, &body, locale)
}

/// The canonical question of an input, for the shared serializer.
fn canon_question(q: &QuizQuestionInput) -> quiz::QuizQuestion {
    quiz::QuizQuestion {
        q: q.prompt.clone(),
        options: q.choices.clone(),
        answer: q.correct_index,
        explanation: q.explanation.clone(),
        concept: q.concept.clone().unwrap_or_default(),
    }
}

fn kit_page(title: &str, body: &str, locale: Locale) -> String {
    let esc_title = escape_html(title);
    let (lang, dir) = (locale.code, locale.dir());
    format!(
        "<!doctype html>\n<html lang=\"{lang}\" dir=\"{dir}\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"color-scheme\" content=\"dark light\">\n<title>{esc_title}</title>\n<style>{KIT_PAGE_CSS}</style>\n</head>\n<body>\n<main class=\"dk-page\">\n{body}\n</main>\n</body>\n</html>\n"
    )
}


/// Compile a self-contained offline HTML quiz: one `<didactum-quiz>` holding the canonical bare
/// JSON array `[{ q, options, answer, explanation, concept }]` that `kit.js` renders.
pub fn compile_quiz_html(
    title: &str,
    summary: &str,
    difficulty: Difficulty,
    questions: &[QuizQuestionInput],
    locale: Locale,
) -> String {
    let items: Vec<quiz::QuizQuestion> = questions.iter().map(canon_question).collect();
    let esc_title = escape_html(title);
    let esc_summary = escape_html(summary);
    let text = kit_page_text(locale);
    let level = match difficulty {
        Difficulty::Introductory => text.levels[0],
        Difficulty::Intermediate => text.levels[1],
        Difficulty::Advanced => text.levels[2],
    };
    let (quiz, esc_level) = (text.quiz, escape_html(level));
    let esc_diff = escape_html(difficulty.as_str());
    let body = format!(
        "<header class=\"dk-hero\">\n<span class=\"dk-badge\">{quiz} · {esc_level}</span>\n<h1>{esc_title}</h1>\n<p>{esc_summary}</p>\n</header>\n<didactum-quiz data-title=\"{esc_title}\" data-difficulty=\"{esc_diff}\">\n{}\n</didactum-quiz>",
        quiz::quiz_json_script(&items)
    );
    kit_page(title, &body, locale)
}

/// Compile a self-contained offline HTML flashcard deck: one `<didactum-flashcards>` holding the
/// canonical bare JSON array `[{ front, back, hint? }]` that `kit.js` renders.
pub fn compile_flashcards_html(title: &str, cards: &[FlashcardInput], locale: Locale) -> String {
    let items: Vec<Value> = cards
        .iter()
        .map(|c| {
            let hint = c.hint.as_deref().map(str::trim).filter(|h| !h.is_empty()).map(String::from);
            quiz::Card { front: c.front.clone(), back: c.back.clone(), hint }.to_json()
        })
        .collect();
    let esc_title = escape_html(title);
    let text = kit_page_text(locale);
    let count = text.cards.replace("{n}", &cards.len().to_string());
    let (flip, keys) = (text.flip, text.keys);
    let body = format!(
        "<header class=\"dk-hero\">\n<span class=\"dk-badge\">{count}</span>\n<h1>{esc_title}</h1>\n<p>{flip}</p>\n</header>\n<didactum-flashcards data-title=\"{esc_title}\">\n{}\n</didactum-flashcards>\n<p class=\"dk-tip\">{keys}</p>",
        quiz::json_script(&items)
    );
    kit_page(title, &body, locale)
}

/// One slide of a `create_slideshow` call. `body_html` and `visual_svg` are model-authored and
/// pass through [`sanitize_fragment`] before they reach the page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlideInput {
    pub id: String,
    pub title: String,
    pub layout: Option<String>,
    pub eyebrow: Option<String>,
    pub body_html: Option<String>,
    pub visual_svg: Option<String>,
    pub builds: Vec<String>,
    pub notes: Option<String>,
    pub quiz: Option<QuizQuestionInput>,
}

/// A parsed `create_slideshow` call: the explainer to save plus what the model should hear back.
#[derive(Debug, Clone)]
pub struct SlideshowBuild {
    pub request: CreateExplainerRequest,
    pub slide_ids: Vec<String>,
    pub warnings: Vec<String>,
}

/// The compiled deck fills its frame: a full-viewport stage instead of the reading column.
const SLIDESHOW_PAGE_CSS: &str = r#"
  :root { color-scheme: dark light; }
  html, html body { height: 100%; }
  html body { max-width: none; margin: 0; padding: 0; background: var(--dk-bg, #15251f); }
  body > didactum-deck { height: 100vh; max-height: none; margin: 0; border-radius: 0; aspect-ratio: auto; }
"#;

fn notes_html(notes: &str) -> String {
    notes
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| format!("<p>{}</p>", escape_html(p)))
        .collect()
}

/// Compile slides into one self-contained offline page holding a `<didactum-deck>` that `kit.js`
/// runs: a 16:9 stage, `data-build` reveals, `<aside data-notes>` speaker notes, and embedded
/// `<didactum-quiz>` self-checks. Every slide keeps the stable `data-slide-id` it was given.
pub fn compile_slideshow_html(title: &str, theme: Option<&str>, slides: &[SlideInput], locale: Locale) -> String {
    let theme = theme
        .filter(|t| DECK_THEMES.contains(t))
        .map(|t| format!(" theme=\"{t}\""))
        .unwrap_or_default();
    let mut deck = format!("<didactum-deck ratio=\"16:9\"{theme} data-title=\"{}\">\n", escape_html(title));
    for (index, slide) in slides.iter().enumerate() {
        let layout = slide
            .layout
            .as_deref()
            .filter(|l| SLIDE_LAYOUTS.contains(l))
            .map(|l| format!(" data-layout=\"{l}\""))
            .unwrap_or_default();
        let esc_title = escape_html(&slide.title);
        deck.push_str(&format!(
            "<didactum-slide data-slide-id=\"{}\" data-title=\"{esc_title}\"{layout}>\n<header>",
            escape_html(&slide.id)
        ));
        if let Some(eyebrow) = slide.eyebrow.as_deref().filter(|e| !e.trim().is_empty()) {
            deck.push_str(&format!("<p class=\"dk-eyebrow\">{}</p>", escape_html(eyebrow.trim())));
        }
        let heading = if index == 0 || slide.layout.as_deref() == Some("hero") { "h1" } else { "h2" };
        deck.push_str(&format!("<{heading}>{esc_title}</{heading}></header>\n"));

        let body = slide.body_html.as_deref().map(|b| sanitize_fragment(b).html).unwrap_or_default();
        if !body.trim().is_empty() || !slide.builds.is_empty() {
            deck.push_str("<div class=\"dk-body\">");
            deck.push_str(body.trim());
            // Compared sides stand as columns of their own; other builds are a list of cues.
            let side_by_side = slide.layout.as_deref() == Some("compare");
            if !slide.builds.is_empty() && !side_by_side {
                deck.push_str("<ul class=\"dk-builds\">");
            }
            for (n, cue) in slide.builds.iter().enumerate() {
                let tag = if side_by_side { "p" } else { "li" };
                deck.push_str(&format!("<{tag} data-build=\"{}\">{}</{tag}>", n + 1, escape_html(cue)));
            }
            if !slide.builds.is_empty() && !side_by_side {
                deck.push_str("</ul>");
            }
            deck.push_str("</div>\n");
        }
        if let Some(svg) = slide.visual_svg.as_deref().map(|s| sanitize_fragment(s).html).filter(|s| !s.trim().is_empty()) {
            deck.push_str(&format!("<figure class=\"dk-visual\">{}</figure>\n", svg.trim()));
        }
        if let Some(q) = &slide.quiz {
            deck.push_str(&format!("<didactum-quiz>{}</didactum-quiz>\n", quiz::quiz_json_script(&[canon_question(q)])));
        }
        if let Some(notes) = slide.notes.as_deref().map(notes_html).filter(|n| !n.is_empty()) {
            deck.push_str(&format!("<aside data-notes>{notes}</aside>\n"));
        }
        deck.push_str("</didactum-slide>\n");
    }
    deck.push_str("</didactum-deck>");

    let source = source_json_script(&json!({
        "title": title,
        "theme": theme,
        "slides": slides,
    }));
    let (lang, dir) = (locale.code, locale.dir());
    format!(
        "<!doctype html>\n<html lang=\"{lang}\" dir=\"{dir}\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"color-scheme\" content=\"dark light\">\n<title>{}</title>\n<style>{SLIDESHOW_PAGE_CSS}</style>\n</head>\n<body>\n{deck}\n{source}\n</body>\n</html>\n",
        escape_html(title)
    )
}

/// The first string among `keys` (models mix camelCase and snake_case).
fn str_alias<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_str)).map(str::trim).filter(|s| !s.is_empty())
}

fn parse_slide_quiz(raw: &Value, at: &str) -> Result<QuizQuestionInput, String> {
    quiz::normalize_question(raw).map(input_question).map_err(|problem| format!("{at}.quiz {problem}"))
}

/// A normalized question as the tool request carries it.
fn input_question(q: quiz::QuizQuestion) -> QuizQuestionInput {
    QuizQuestionInput {
        prompt: q.q,
        choices: q.options,
        correct_index: q.answer,
        explanation: q.explanation,
        concept: Some(q.concept).filter(|c| !c.is_empty()),
    }
}

/// Parse a `create_slideshow` payload, sanitize its HTML and SVG fragments, and compile the deck.
pub fn parse_create_slideshow_args(args: &Value, locale: Locale) -> Result<SlideshowBuild, String> {
    parse_create_slideshow_args_tallied(args, locale, &mut None)
}

/// [`parse_create_slideshow_args`], also reporting what the sanitizer did.
pub fn parse_create_slideshow_args_tallied(
    args: &Value,
    locale: Locale,
    tally: &mut Option<SanitizerTally>,
) -> Result<SlideshowBuild, String> {
    let title = required_str(args, "title", limits::TITLE_MAX)?;
    let raw_slides = args
        .get("slides")
        .and_then(Value::as_array)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required non-empty array field 'slides'".to_string())?;
    if raw_slides.len() > MAX_SLIDES {
        return Err(format!("'slides' has {} slides; split the deck (at most {MAX_SLIDES})", raw_slides.len()));
    }
    let mut warnings = Vec::new();
    let theme = optional_trimmed(args, "theme");
    if let Some(t) = theme.as_deref().filter(|t| !DECK_THEMES.contains(t)) {
        warnings.push(format!("unknown theme \"{t}\" ignored (use {})", DECK_THEMES.join(", ")));
    }

    let mut stripped = 0usize;
    let mut slides: Vec<SlideInput> = Vec::with_capacity(raw_slides.len());
    for (index, raw) in raw_slides.iter().enumerate() {
        let at = format!("slides[{index}]");
        let slide_title = str_alias(raw, &["title"])
            .map(|t| truncate_chars(t, limits::TITLE_MAX))
            .ok_or_else(|| format!("{at}: missing required string field 'title'"))?;
        // Stable, unique, kebab-case ids: the handle for every later surgical patch.
        let given = str_alias(raw, &["id", "slide_id", "slideId"]).unwrap_or_default();
        let mut id = slide_id_from(given).or_else(|| slide_id_from(&slide_title)).unwrap_or_default();
        if id.is_empty() || slides.iter().any(|s| s.id == id) {
            id = format!("{}-{}", if id.is_empty() { "slide" } else { &id }, index + 1);
        }
        let layout = str_alias(raw, &["layout"]).map(str::to_ascii_lowercase);
        if let Some(l) = layout.as_deref().filter(|l| !SLIDE_LAYOUTS.contains(l)) {
            warnings.push(format!("{at}: unknown layout \"{l}\" ignored (use {})", SLIDE_LAYOUTS.join(", ")));
        }
        let mut fragment = |keys: &[&str]| {
            str_alias(raw, keys).map(|html| {
                let clean = sanitize_fragment(html);
                stripped += clean.stripped;
                clean.html
            })
        };
        let body_html = fragment(&["bodyHtml", "body_html", "body"]);
        let visual_svg = fragment(&["visualSvg", "visual_svg", "svg"]);
        let builds: Vec<String> = raw
            .get("builds")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect())
            .unwrap_or_default();
        let quiz = raw.get("quiz").filter(|q| q.is_object()).map(|q| parse_slide_quiz(q, &at)).transpose()?;
        // Unset layouts follow the slide's job.
        let has_body = body_html.is_some() || !builds.is_empty();
        let layout = layout.filter(|l| SLIDE_LAYOUTS.contains(&l.as_str())).or_else(|| {
            match (index, quiz.is_some(), visual_svg.is_some(), has_body) {
                (_, true, _, _) => Some("quiz"),
                (0, ..) => Some("hero"),
                (_, _, true, true) => Some("split"),
                (_, _, true, false) => Some("diagram"),
                _ => None,
            }
            .map(String::from)
        });
        slides.push(SlideInput {
            id,
            title: slide_title,
            layout,
            eyebrow: str_alias(raw, &["eyebrow"]).map(String::from),
            body_html,
            visual_svg,
            builds,
            notes: str_alias(raw, &["notes"]).map(String::from),
            quiz,
        });
    }
    if stripped > 0 {
        warnings.push(format!("stripped {stripped} unsafe element(s) or attribute(s) from slide HTML/SVG"));
    }

    let html = compile_slideshow_html(&title, theme.as_deref(), &slides, locale);
    let sanitized = sanitize_explainer_html(&html);
    *tally = Some(SanitizerTally {
        kind: ExplainerKind::Slideshow,
        stripped: stripped + sanitized.total_stripped(),
        rejected: !sanitized.errors.is_empty(),
    });
    reject_unrenderable(&sanitized)?;
    warnings.extend(sanitized.warnings);

    let mut tags = vec![SLIDESHOW_TAG.to_string()];
    tags.extend(parse_tags(args.get("tags")).into_iter().filter(|t| !t.eq_ignore_ascii_case(SLIDESHOW_TAG)));
    tags.truncate(limits::TAGS_PER_EXPLAINER);
    let summary = optional_trimmed(args, "summary")
        .map(|s| truncate_chars(&s, limits::SUMMARY_MAX))
        .unwrap_or_else(|| format!("{}-slide interactive slideshow: {title}", slides.len()));
    Ok(SlideshowBuild {
        request: CreateExplainerRequest {
            slug: normalize_slug(optional_str(args, "slug"), &title),
            title,
            kind: ExplainerKind::Slideshow,
            difficulty: optional_str(args, "difficulty").map(Difficulty::parse).unwrap_or(Difficulty::Intermediate),
            summary,
            subject_name: str_alias(args, &["subject", "subject_name"]).map(String::from),
            topic_name: str_alias(args, &["topic", "topic_name"]).map(String::from),
            tags,
            html: sanitized.html,
            version_note: "Initial slideshow".to_string(),
        },
        slide_ids: slides.into_iter().map(|s| s.id).collect(),
        warnings,
    })
}

/// Run `load_skill` against `BUILTIN_SKILLS`.
pub fn execute_load_skill(args: &Value) -> Result<Value, String> {
    execute_load_skill_with_registry(args, &SkillRegistry::builtin())
}

/// Run `load_skill` against a layered [`SkillRegistry`]: `"list"` names every built-in and
/// hot-loaded skill; a skill id returns its full craft guide.
pub fn execute_load_skill_with_registry(
    args: &Value,
    registry: &SkillRegistry,
) -> Result<Value, String> {
    let wanted = optional_str_alias(args, &["skill_id", "skillId", "skill", "id", "name"])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("list");
    if wanted.eq_ignore_ascii_case("list") {
        let skills: Vec<Value> = registry
            .all()
            .iter()
            .map(|s| {
                let mut item = json!({ "id": s.id, "title": s.title, "summary": s.summary });
                if !s.aliases.is_empty() {
                    item["aliases"] = json!(s.aliases);
                }
                item
            })
            .collect();
        return Ok(json!({ "ok": true, "skills": skills }));
    }
    let skill = registry.find(wanted).ok_or_else(|| {
        let ids: Vec<&str> = registry.all().iter().map(|s| s.id.as_str()).collect();
        format!("unknown skill '{wanted}'; choose one of: list, {}", ids.join(", "))
    })?;
    Ok(json!({ "ok": true, "skill": skill.id, "title": skill.title, "instructions": skill.instructions }))
}

/// The explainer a slide-level `patch_explainer` call targets: `Some` when it sends `slide_id`
/// instead of a whole `html` document, so the host must read the saved deck first.
pub fn slide_patch_target(args: &Value) -> Option<String> {
    let wants_slide = optional_trimmed_alias(args, &["slide_id", "slideId"]).is_some()
        && optional_trimmed(args, "html").is_none();
    wants_slide
        .then(|| optional_trimmed_alias(args, &["explainer_id", "explainerId", "id"]))
        .flatten()
}

/// Turn a slide-level `patch_explainer` call into an ordinary one: splice `slide_html` into the
/// saved deck `current_html` in place of `slide_id`, every other byte untouched.
pub fn resolve_slide_patch(args: &Value, current_html: &str) -> Result<Value, String> {
    let slide_id = required_nonempty_alias(args, &["slide_id", "slideId"])?;
    let slide_html = required_nonempty_alias(args, &["slide_html", "slideHtml"])?;
    let html = replace_slide(current_html, slide_id, slide_html)?;
    let mut resolved = args.clone();
    if let Some(map) = resolved.as_object_mut() {
        map.remove("slide_id");
        map.remove("slideId");
        map.remove("slide_html");
        map.remove("slideHtml");
        map.insert("html".to_string(), Value::String(html));
    }
    Ok(resolved)
}

/// Study Kit markup that cannot render is refused BEFORE anything is saved, so the model sees
/// the exact fix on its next turn instead of the learner seeing an error box.
/// What sanitizing one model-authored explainer did, as numbers: for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SanitizerTally {
    pub kind: ExplainerKind,
    /// External scripts, links, imports and iframes removed.
    pub stripped: usize,
    /// The HTML could not render and was refused.
    pub rejected: bool,
}

/// Sanitize model-authored HTML, noting the outcome in `tally` whether or not it is refused.
pub(crate) fn sanitize_model_html(
    raw_html: &str,
    kind: ExplainerKind,
    tally: &mut Option<SanitizerTally>,
) -> Result<SanitizeReport, String> {
    let sanitized = sanitize_explainer_html(raw_html);
    *tally = Some(SanitizerTally {
        kind,
        stripped: sanitized.total_stripped(),
        rejected: !sanitized.errors.is_empty(),
    });
    reject_unrenderable(&sanitized)?;
    Ok(sanitized)
}

fn reject_unrenderable(report: &SanitizeReport) -> Result<(), String> {
    if report.errors.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Nothing was saved: {} Study Kit element(s) cannot render. {} Apply the fix and call the tool again with the complete HTML.",
        report.errors.len(),
        report.errors.join(" ")
    ))
}

/// Keys a lesson-writing call may carry. A quote inside `html` only ends the string when what
/// follows is one of these (or the end of the document), so inline JSON in a page stays inline.
const LESSON_KEYS: &[&str] = &[
    "title", "slug", "kind", "difficulty", "summary", "subject", "topic", "tags", "html",
    "version_note", "versionNote", "explainer_id", "explainerId", "slide_id", "slideId",
    "slide_html", "slideHtml", "subject_color", "subjectColor", "subject_icon", "subjectIcon",
    "name", "arguments",
];

/// Repair the JSON slips models make around a large `html` string: unescaped quotes, raw
/// newlines, lone backslashes (LaTeX) and trailing commas. A cut-off document is never closed,
/// so half a lesson is never saved. The caller still has to parse the result.
pub(crate) fn repair_lesson_json(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    let mut open = Vec::new();
    let (mut in_string, mut is_key, mut last) = (false, false, ' ');
    let mut chars = raw.char_indices();
    while let Some((at, c)) = chars.next() {
        let rest = &raw[at + c.len_utf8()..];
        if !in_string {
            match c {
                '"' => {
                    in_string = true;
                    is_key = open.last() == Some(&'{') && matches!(last, '{' | ',');
                }
                '{' | '[' => open.push(c),
                '}' | ']' => {
                    open.pop();
                }
                ',' if rest.trim_start().starts_with(['}', ']']) => continue,
                _ => {}
            }
            if !c.is_whitespace() {
                last = c;
            }
            out.push(c);
            continue;
        }
        match c {
            '\\' => {
                let mut next = rest.chars();
                match next.next() {
                    Some(e @ ('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't')) => {
                        out.push('\\');
                        out.push(e);
                        chars.next();
                    }
                    Some('u') if next.take(4).filter(char::is_ascii_hexdigit).count() == 4 => out.push('\\'),
                    _ => out.push_str("\\\\"),
                }
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            '"' => {
                if quote_ends_string(rest, is_key, &open) {
                    in_string = false;
                    last = '"';
                    out.push('"');
                } else {
                    out.push_str("\\\"");
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn quote_ends_string(rest: &str, is_key: bool, open: &[char]) -> bool {
    let rest = rest.trim_start();
    if is_key {
        return rest.starts_with(':');
    }
    let mut chars = rest.chars();
    let Some(first) = chars.next() else { return true };
    let after = chars.as_str().trim_start();
    let inside = open.last().copied();
    match first {
        ',' if inside == Some('[') => after.starts_with(['"', ']']),
        ',' => {
            after.starts_with('}')
                || LESSON_KEYS.iter().any(|key| {
                    after
                        .strip_prefix('"')
                        .and_then(|a| a.strip_prefix(key))
                        .and_then(|a| a.strip_prefix('"'))
                        .is_some_and(|a| a.trim_start().starts_with(':'))
                })
        }
        '}' | ']' if inside == Some(if first == '}' { '{' } else { '[' }) => {
            if open.len() == 1 {
                after.is_empty() || after == "```"
            } else {
                after.starts_with([',', '}', ']'])
            }
        }
        _ => false,
    }
}

/// Parse and normalize a `create_explainer` tool invocation payload.
pub fn parse_create_explainer_args(args: &Value) -> Result<(CreateExplainerRequest, Vec<String>), String> {
    parse_create_explainer_args_tallied(args, &mut None)
}

const LESSON_HTML_PRIMITIVES: &[&str] = &[
    "<didactum-deck",
    "<didactum-stepper",
    "<didactum-perspectives",
];

const LESSON_TEXT_INDICATORS: &[&str] = &[
    "lesson",
    "tutorial",
    "walkthrough",
    "crash course",
    "study guide",
    "module",
];

const NON_LESSON_TEXT_INDICATORS: &[&str] = &[
    "quiz",
    "quizzes",
    "flashcard",
    "flashcards",
    "cheatsheet",
    "cheat sheet",
];

/// Returns `true` when `phrase` (already lowercase) occurs in `haystack_lower` on word boundaries.
fn contains_whole_phrase(haystack_lower: &str, phrase: &str) -> bool {
    let is_word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    haystack_lower.match_indices(phrase).any(|(at, _)| {
        !is_word(haystack_lower[..at].chars().next_back())
            && !is_word(haystack_lower[at + phrase.len()..].chars().next())
    })
}

/// Resolve `create_explainer`'s `kind` with smart lesson inference:
/// - Explicit `lesson`, `quiz`, `flashcards`, and `cheatsheet` are always preserved.
/// - Explicit `explainer` promotes to `Lesson` only when `title` or `tags` explicitly contains the
///   whole word `"lesson"` (case-insensitive) and `title` does not explicitly say `"explainer"`.
/// - When `kind` is omitted or unparseable, infer `Lesson` from structured lesson Study Kit HTML
///   primitives or whole-word lesson indicators in `title`/`summary`/`tags` (unless quiz,
///   flashcards, or cheatsheet indicators are also present); otherwise default to `Explainer`.
fn infer_create_explainer_kind(
    explicit: Option<ExplainerKind>,
    title: &str,
    summary: &str,
    tags: &[String],
    raw_html: &str,
) -> ExplainerKind {
    match explicit {
        Some(ExplainerKind::Lesson) => ExplainerKind::Lesson,
        Some(ExplainerKind::Quiz) => ExplainerKind::Quiz,
        Some(ExplainerKind::Flashcards) => ExplainerKind::Flashcards,
        Some(ExplainerKind::Cheatsheet) => ExplainerKind::Cheatsheet,
        Some(other @ (ExplainerKind::Board | ExplainerKind::Slideshow | ExplainerKind::Notebook | ExplainerKind::Test)) => other,
        Some(ExplainerKind::Explainer) => {
            let title_lc = title.to_lowercase();
            let title_says_explainer = contains_whole_phrase(&title_lc, "explainer");
            let has_lesson = contains_whole_phrase(&title_lc, "lesson")
                || tags
                    .iter()
                    .any(|t| contains_whole_phrase(&t.to_lowercase(), "lesson"));
            if has_lesson && !title_says_explainer {
                ExplainerKind::Lesson
            } else {
                ExplainerKind::Explainer
            }
        }
        None => {
            let html_lc = raw_html.to_ascii_lowercase();
            if LESSON_HTML_PRIMITIVES.iter().any(|tag| html_lc.contains(tag)) {
                return ExplainerKind::Lesson;
            }
            let title_lc = title.to_lowercase();
            let summary_lc = summary.to_lowercase();
            let tags_lc: Vec<String> = tags.iter().map(|t| t.to_lowercase()).collect();
            let any_contains = |phrases: &[&str]| {
                phrases.iter().any(|p| {
                    contains_whole_phrase(&title_lc, p)
                        || contains_whole_phrase(&summary_lc, p)
                        || tags_lc.iter().any(|t| contains_whole_phrase(t, p))
                })
            };
            if any_contains(LESSON_TEXT_INDICATORS) && !any_contains(NON_LESSON_TEXT_INDICATORS) {
                ExplainerKind::Lesson
            } else {
                ExplainerKind::Explainer
            }
        }
    }
}

/// [`parse_create_explainer_args`], also reporting what the sanitizer did.
pub fn parse_create_explainer_args_tallied(
    args: &Value,
    tally: &mut Option<SanitizerTally>,
) -> Result<(CreateExplainerRequest, Vec<String>), String> {
    let title = required_str(args, "title", limits::TITLE_MAX)?;
    let summary = required_str(args, "summary", limits::SUMMARY_MAX)?;
    let raw_html = required_nonempty_str(args, "html")?;
    let slug = normalize_slug(optional_str(args, "slug"), &title);
    let difficulty = optional_str(args, "difficulty")
        .map(Difficulty::parse)
        .unwrap_or(Difficulty::Intermediate);
    let subject_name = optional_trimmed(args, "subject");
    let topic_name = optional_trimmed(args, "topic");
    let tags = parse_tags(args.get("tags"));
    let explicit_kind = optional_str(args, "kind").and_then(ExplainerKind::parse);
    let kind = infer_create_explainer_kind(explicit_kind, &title, &summary, &tags, raw_html);
    let version_note = optional_trimmed(args, "version_note")
        .unwrap_or_else(|| "Initial explainer".to_string());

    let sanitized = sanitize_model_html(raw_html, kind, tally)?;
    Ok((
        CreateExplainerRequest {
            title,
            slug,
            kind,
            difficulty,
            summary,
            subject_name,
            topic_name,
            tags,
            html: sanitized.html,
            version_note,
        },
        sanitized.warnings,
    ))
}

/// Parse and normalize a `patch_explainer` tool invocation payload.
pub fn parse_patch_explainer_args(args: &Value) -> Result<(PatchExplainerRequest, Vec<String>), String> {
    parse_patch_explainer_args_tallied(args, &mut None)
}

/// [`parse_patch_explainer_args`], also reporting what the sanitizer did. A patch does not say
/// its explainer's kind, so the tally names the default kind.
pub fn parse_patch_explainer_args_tallied(
    args: &Value,
    tally: &mut Option<SanitizerTally>,
) -> Result<(PatchExplainerRequest, Vec<String>), String> {
    let explainer_id = required_nonempty_alias(args, &["explainer_id", "explainerId", "id"])?
        .trim()
        .to_string();
    let raw_html = required_nonempty_str(args, "html").map_err(|e| {
        format!("{e} (or, for a slideshow, send slide_id + slide_html to replace one slide)")
    })?;
    let version_note = optional_trimmed_alias(args, &["version_note", "versionNote", "note"])
        .map(|s| truncate_chars(&s, 240))
        .unwrap_or_else(|| "Updated lesson".to_string());
    let title = optional_trimmed(args, "title").map(|s| truncate_chars(&s, limits::TITLE_MAX));
    let summary = optional_trimmed(args, "summary").map(|s| truncate_chars(&s, limits::SUMMARY_MAX));
    let difficulty = optional_str(args, "difficulty").map(Difficulty::parse);
    let tags = args
        .get("tags")
        .filter(|v| !v.is_null())
        .map(|v| parse_tags(Some(v)));

    let sanitized = sanitize_model_html(raw_html, ExplainerKind::Explainer, tally)?;
    Ok((
        PatchExplainerRequest {
            explainer_id,
            title,
            summary,
            difficulty,
            tags,
            html: sanitized.html,
            version_note,
        },
        sanitized.warnings,
    ))
}

/// Parse a `create_quiz` tool invocation payload and compile its offline HTML.
pub fn parse_create_quiz_args(args: &Value, locale: Locale) -> Result<CreateQuizRequest, String> {
    let title = required_str(args, "title", limits::TITLE_MAX)?;
    let slug = normalize_slug(optional_str(args, "slug"), &title);
    let summary = optional_trimmed(args, "summary")
        .map(|s| truncate_chars(&s, limits::SUMMARY_MAX))
        .unwrap_or_else(|| format!("Interactive quiz on {title}"));
    let difficulty = optional_str(args, "difficulty")
        .map(Difficulty::parse)
        .unwrap_or(Difficulty::Intermediate);
    let subject_name = optional_trimmed_alias(args, &["subject", "subject_name", "subjectName"]);
    let topic_name = optional_trimmed_alias(args, &["topic", "topic_name", "topicName"]);
    let tags = parse_tags(args.get("tags"));
    let source_explainer_id =
        optional_trimmed_alias(args, &["source_explainer_id", "sourceExplainerId"]);

    let questions_val = args
        .get("questions")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing required array field 'questions'".to_string())?;
    if questions_val.is_empty() {
        return Err("'questions' must contain at least one question".to_string());
    }

    let mut questions = Vec::with_capacity(questions_val.len());
    for (idx, qv) in questions_val.iter().enumerate() {
        questions.push(
            quiz::normalize_question(qv)
                .map(input_question)
                .map_err(|problem| format!("questions[{idx}] {problem}"))?,
        );
    }

    let compiled_html = compile_quiz_html(&title, &summary, difficulty, &questions, locale);
    let sanitized = sanitize_explainer_html(&compiled_html);
    reject_unrenderable(&sanitized)?;

    Ok(CreateQuizRequest {
        title,
        slug,
        summary,
        difficulty,
        subject_name,
        topic_name,
        tags,
        questions,
        html: sanitized.html,
        source_explainer_id,
    })
}

/// Parse a `create_flashcards` tool invocation payload and optionally compile an offline deck.
pub fn parse_create_flashcards_args(args: &Value, locale: Locale) -> Result<CreateFlashcardsRequest, String> {
    let cards_val = args
        .get("cards")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing required array field 'cards'".to_string())?;
    if cards_val.is_empty() {
        return Err("'cards' must contain at least one flashcard".to_string());
    }

    let mut cards = Vec::with_capacity(cards_val.len());
    for (idx, cv) in cards_val.iter().enumerate() {
        let card = quiz::normalize_card(cv).map_err(|problem| format!("cards[{idx}] {problem}"))?;
        cards.push(FlashcardInput { front: card.front, back: card.back, hint: card.hint });
    }

    let explainer_id = optional_trimmed_alias(args, &["explainer_id", "explainerId", "id"]);
    let title = optional_trimmed(args, "title").map(|s| truncate_chars(&s, limits::TITLE_MAX));
    let create_deck = parse_bool_lenient(
        args.get("create_deck_explainer")
            .or_else(|| args.get("createDeckExplainer")),
    )
    .unwrap_or(explainer_id.is_none());

    let deck_title = title
        .clone()
        .unwrap_or_else(|| "Flashcards Study Deck".to_string());
    let slug = if create_deck {
        Some(normalize_slug(optional_str(args, "slug"), &deck_title))
    } else {
        optional_str(args, "slug").map(|s| normalize_slug(Some(s), &deck_title))
    };
    let deck_html = if create_deck {
        let sanitized = sanitize_explainer_html(&compile_flashcards_html(&deck_title, &cards, locale));
        reject_unrenderable(&sanitized)?;
        Some(sanitized.html)
    } else {
        None
    };

    Ok(CreateFlashcardsRequest {
        explainer_id,
        title: if create_deck { Some(deck_title) } else { title },
        slug,
        subject_name: optional_trimmed(args, "subject"),
        topic_name: optional_trimmed(args, "topic"),
        tags: parse_tags(args.get("tags")),
        cards,
        deck_html,
    })
}

fn validate_exam_date(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return Err("field 'exam_date' must be YYYY-MM-DD or \"\" to clear".to_string());
    }
    let y: i32 = parts[0].parse().map_err(|_| "invalid year in 'exam_date'".to_string())?;
    let m: u32 = parts[1].parse().map_err(|_| "invalid month in 'exam_date'".to_string())?;
    let d: u32 = parts[2].parse().map_err(|_| "invalid day in 'exam_date'".to_string())?;
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if leap { 29 } else { 28 },
        _ => 0,
    };
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=max_d).contains(&d) {
        return Err(format!("invalid calendar date '{trimmed}' for 'exam_date'"));
    }
    Ok(trimmed.to_string())
}

/// Parse a `save_learner_profile` payload. The three SETUP answers are required unless only
/// `exam_date` is being updated on an existing profile.
pub fn parse_save_learner_profile_args(args: &Value) -> Result<SaveLearnerProfileRequest, String> {
    const MAX: usize = 200;
    let exam_date = match args.get("exam_date").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| "field 'exam_date' must be a string".to_string())?;
            Some(validate_exam_date(s)?)
        }
    };
    let setup_omitted = ["who", "location", "use_case"]
        .iter()
        .all(|k| args.get(k).is_none_or(Value::is_null));
    let required = |key: &str| required_str(args, key, MAX).map(Some);
    let optional = |key: &str| Ok::<_, String>(optional_trimmed(args, key).map(|s| truncate_chars(&s, MAX)));
    let (who, location, use_case) = if exam_date.is_some() && setup_omitted {
        (None, None, None)
    } else {
        (required("who")?, required("location")?, required("use_case")?)
    };
    Ok(SaveLearnerProfileRequest {
        who,
        location,
        use_case,
        level: optional("level")?,
        answer_length: optional("answer_length")?,
        hates: optional("hates")?,
        language: optional("language")?,
        exam_date,
    })
}

fn parse_optional_kind(args: &Value) -> Result<Option<ExplainerKind>, String> {
    let Some(val) = args.get("kind").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let raw = val
        .as_str()
        .ok_or_else(|| "field 'kind' must be a string".to_string())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    ExplainerKind::parse(trimmed).map(Some).ok_or_else(|| {
        format!(
            "invalid kind '{trimmed}'; choose one of: lesson, quiz, flashcards, explainer, cheatsheet"
        )
    })
}

fn parse_optional_difficulty(args: &Value) -> Result<Option<Difficulty>, String> {
    let Some(val) = args.get("difficulty").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let raw = val
        .as_str()
        .ok_or_else(|| "field 'difficulty' must be a string".to_string())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "introductory" | "beginner" | "easy" => Ok(Some(Difficulty::Introductory)),
        "intermediate" | "medium" => Ok(Some(Difficulty::Intermediate)),
        "advanced" | "hard" => Ok(Some(Difficulty::Advanced)),
        _ => Err(format!(
            "invalid difficulty '{trimmed}'; choose one of: introductory, intermediate, advanced"
        )),
    }
}

/// Returns `Some("")` if `key` is explicitly present as an empty/whitespace string (to clear a field),
/// `Some(trimmed)` if non-empty, or `None` when omitted/null.
fn optional_clearable_trimmed(obj: &Value, key: &str) -> Option<String> {
    optional_str(obj, key).map(|s| s.trim().to_string())
}

pub fn parse_organize_library_args(args: &Value) -> Result<OrganizeLibraryRequest, String> {
    let action = match args.get("action").filter(|v| !v.is_null()) {
        None => OrganizeLibraryAction::UpdateItem,
        Some(val) => {
            let raw = val
                .as_str()
                .ok_or_else(|| "field 'action' must be a string".to_string())?;
            OrganizeLibraryAction::parse(raw).ok_or_else(|| {
                format!(
                    "unknown action '{raw}'; choose one of: list, update_item, delete_item, create_subject, rename_subject, delete_subject, rename_topic, delete_topic"
                )
            })?
        }
    };

    match action {
        OrganizeLibraryAction::List => Ok(OrganizeLibraryRequest {
            action,
            subject_name: optional_trimmed(args, "subject")
                .or_else(|| optional_trimmed(args, "subject_id")),
            topic_name: optional_trimmed(args, "topic")
                .or_else(|| optional_trimmed(args, "topic_id")),
            kind: parse_optional_kind(args)?,
            ..Default::default()
        }),
        OrganizeLibraryAction::UpdateItem => {
            let explainer_id = required_nonempty_str(args, "explainer_id")
                .or_else(|err| required_nonempty_str(args, "id").map_err(|_| err))
                .map_err(|e| format!("{e} (required for action 'update_item')"))?
                .trim()
                .to_string();
            Ok(OrganizeLibraryRequest {
                action,
                explainer_id: Some(explainer_id),
                title: optional_trimmed(args, "title").map(|s| truncate_chars(&s, limits::TITLE_MAX)),
                summary: optional_trimmed(args, "summary")
                    .map(|s| truncate_chars(&s, limits::SUMMARY_MAX)),
                kind: parse_optional_kind(args)?,
                difficulty: parse_optional_difficulty(args)?,
                subject_name: optional_clearable_trimmed(args, "subject")
                    .or_else(|| optional_clearable_trimmed(args, "subject_id")),
                topic_name: optional_clearable_trimmed(args, "topic")
                    .or_else(|| optional_clearable_trimmed(args, "topic_id")),
                new_name: None,
                tags: args
                    .get("tags")
                    .filter(|v| !v.is_null())
                    .map(|v| parse_tags(Some(v))),
                pinned: args.get("pinned").and_then(Value::as_bool),
                subject_color: optional_trimmed(args, "subject_color"),
                subject_icon: optional_trimmed(args, "subject_icon"),
            })
        }
        OrganizeLibraryAction::DeleteItem => {
            let explainer_id = required_nonempty_str(args, "explainer_id")
                .or_else(|err| required_nonempty_str(args, "id").map_err(|_| err))
                .map_err(|e| format!("{e} (required for action 'delete_item')"))?
                .trim()
                .to_string();
            Ok(OrganizeLibraryRequest {
                action,
                explainer_id: Some(explainer_id),
                ..Default::default()
            })
        }
        OrganizeLibraryAction::CreateSubject => {
            let subject = required_str(args, "subject", limits::TITLE_MAX)
                .map_err(|e| format!("{e} (required for action 'create_subject')"))?;
            Ok(OrganizeLibraryRequest {
                action,
                subject_name: Some(subject),
                topic_name: optional_trimmed(args, "topic")
                    .map(|s| truncate_chars(&s, limits::TITLE_MAX)),
                subject_color: optional_trimmed(args, "subject_color"),
                subject_icon: optional_trimmed(args, "subject_icon"),
                ..Default::default()
            })
        }
        OrganizeLibraryAction::RenameSubject => {
            let subject = required_nonempty_str(args, "subject")
                .or_else(|err| required_nonempty_str(args, "subject_id").map_err(|_| err))
                .map_err(|e| format!("{e} (required for action 'rename_subject')"))?
                .trim()
                .to_string();
            let new_name = required_str(args, "new_name", limits::TITLE_MAX)
                .map_err(|e| format!("{e} (required for action 'rename_subject')"))?;
            Ok(OrganizeLibraryRequest {
                action,
                subject_name: Some(subject),
                new_name: Some(new_name),
                ..Default::default()
            })
        }
        OrganizeLibraryAction::DeleteSubject => {
            let subject = required_nonempty_str(args, "subject")
                .or_else(|err| required_nonempty_str(args, "subject_id").map_err(|_| err))
                .map_err(|e| format!("{e} (required for action 'delete_subject')"))?
                .trim()
                .to_string();
            Ok(OrganizeLibraryRequest {
                action,
                subject_name: Some(subject),
                ..Default::default()
            })
        }
        OrganizeLibraryAction::RenameTopic => {
            let topic = required_nonempty_str(args, "topic")
                .or_else(|err| required_nonempty_str(args, "topic_id").map_err(|_| err))
                .map_err(|e| format!("{e} (required for action 'rename_topic')"))?
                .trim()
                .to_string();
            let new_name = required_str(args, "new_name", limits::TITLE_MAX)
                .map_err(|e| format!("{e} (required for action 'rename_topic')"))?;
            Ok(OrganizeLibraryRequest {
                action,
                subject_name: optional_trimmed(args, "subject")
                    .or_else(|| optional_trimmed(args, "subject_id")),
                topic_name: Some(topic),
                new_name: Some(new_name),
                ..Default::default()
            })
        }
        OrganizeLibraryAction::DeleteTopic => {
            let topic = required_nonempty_str(args, "topic")
                .or_else(|err| required_nonempty_str(args, "topic_id").map_err(|_| err))
                .map_err(|e| format!("{e} (required for action 'delete_topic')"))?
                .trim()
                .to_string();
            Ok(OrganizeLibraryRequest {
                action,
                subject_name: optional_trimmed(args, "subject")
                    .or_else(|| optional_trimmed(args, "subject_id")),
                topic_name: Some(topic),
                ..Default::default()
            })
        }
    }
}

pub fn parse_link_concepts_args(args: &Value) -> Result<LinkConceptsRequest, String> {
    let source_id = required_nonempty_alias(args, &["source_id", "sourceId", "from"])?
        .trim()
        .to_string();
    let target_id = required_nonempty_alias(args, &["target_id", "targetId", "to"])?
        .trim()
        .to_string();
    if source_id == target_id {
        return Err("source_id and target_id must be distinct".to_string());
    }
    let relation = optional_trimmed(args, "relation")
        .map(|s| LinkRelation::parse(&s))
        .unwrap_or(LinkRelation::Related);
    Ok(LinkConceptsRequest {
        source_id,
        target_id,
        relation,
    })
}

pub fn parse_search_library_args(args: &Value) -> Result<SearchQuery, String> {
    let q = optional_str_alias(args, &["query", "q", "search", "keyword"])
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let scope = optional_str(args, "scope").and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
        "all" => Some(SearchScope::All),
        "explainers" => Some(SearchScope::Explainers),
        "flashcards" => Some(SearchScope::Flashcards),
        "messages" => Some(SearchScope::Messages),
        "attachments" => Some(SearchScope::Attachments),
        _ => None,
    });
    let subject = optional_trimmed_alias(args, &["subject", "subject_name", "subjectName"]);
    let topic = optional_trimmed_alias(args, &["topic", "topic_name", "topicName"]);
    let kind = optional_str(args, "kind").and_then(ExplainerKind::parse);
    let tag = optional_trimmed(args, "tag");
    let due_only =
        parse_bool_lenient(args.get("due_only").or_else(|| args.get("dueOnly"))).unwrap_or(false);
    let pinned_only = parse_bool_lenient(
        args.get("pinned_only").or_else(|| args.get("pinnedOnly")),
    )
    .unwrap_or(false);
    let max_mastery = parse_f64_lenient(
        args.get("max_mastery").or_else(|| args.get("maxMastery")),
    )
    .map(normalize_mastery_score);
    let limit = parse_u64_lenient(args.get("limit")).map(|n| (n as usize).clamp(1, 50));

    let has_filter = subject.is_some()
        || topic.is_some()
        || kind.is_some()
        || tag.is_some()
        || due_only
        || pinned_only
        || max_mastery.is_some();

    let limit = if q.is_empty() && !has_filter {
        Some(limit.unwrap_or(20))
    } else {
        limit
    };

    Ok(SearchQuery {
        q,
        scope,
        subject,
        topic,
        kind,
        tag,
        due_only,
        pinned_only,
        max_mastery,
        limit,
    })
}

pub fn parse_get_explainer_args(args: &Value) -> Result<String, String> {
    Ok(required_nonempty_alias(args, &["explainer_id", "explainerId", "id", "slug", "id_or_slug"])?
        .trim()
        .to_string())
}

/// Largest slice of an attachment one `inspect_attachment` call returns.
const INSPECT_ATTACHMENT_MAX_CHARS: usize = 6000;

/// Answers `inspect_attachment` from the turn's already-extracted attachments. Pages come from
/// the `--- Page N ---` markers the PDF extractor writes; `query` returns matching lines.
pub fn inspect_attachment(attachments: &[crate::media::ProcessedAttachment], args: &Value) -> Result<Value, String> {
    if attachments.is_empty() {
        return Err("The learner attached no files this turn.".to_string());
    }
    let wanted = optional_trimmed(args, "filename");
    let att = match &wanted {
        Some(name) => attachments
            .iter()
            .find(|a| a.filename.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                let names: Vec<&str> = attachments.iter().map(|a| a.filename.as_str()).collect();
                format!("No attachment named '{name}'. Attached: {}.", names.join(", "))
            })?,
        None => &attachments[0],
    };
    let text = att.extracted_text.as_deref().unwrap_or("").trim();
    if text.is_empty() {
        return Err(format!("'{}' has no readable text. Ask the learner to describe it or resend a clearer copy.", att.filename));
    }
    let page_from = args.get("page_from").and_then(Value::as_u64);
    let page_to = args.get("page_to").and_then(Value::as_u64);
    let query = optional_trimmed(args, "query").map(|q| q.to_lowercase());

    let mut body = if page_from.is_some() || page_to.is_some() {
        let from = page_from.unwrap_or(1);
        let to = page_to.unwrap_or(u64::MAX).max(from);
        let mut keep = false;
        let mut out = Vec::new();
        for line in text.lines() {
            if let Some(n) = line
                .strip_prefix("--- Page ")
                .and_then(|r| r.strip_suffix(" ---"))
                .and_then(|n| n.trim().parse::<u64>().ok())
            {
                keep = n >= from && n <= to;
            }
            if keep {
                out.push(line);
            }
        }
        if out.is_empty() {
            return Err(format!("'{}' has no text on those pages.", att.filename));
        }
        out.join("\n")
    } else {
        text.to_string()
    };
    if let Some(q) = &query {
        let lines: Vec<&str> = body.lines().collect();
        let mut hits = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if line.to_lowercase().contains(q.as_str()) {
                let lo = i.saturating_sub(1);
                let hi = (i + 2).min(lines.len());
                hits.push(lines[lo..hi].join("\n"));
            }
        }
        if hits.is_empty() {
            return Err(format!("No line in '{}' contains '{q}'.", att.filename));
        }
        body = hits.join("\n...\n");
    }
    let total = body.chars().count();
    let clipped: String = body.chars().take(INSPECT_ATTACHMENT_MAX_CHARS).collect();
    Ok(json!({
        "ok": true,
        "filename": att.filename,
        "text": clipped,
        "truncated": total > INSPECT_ATTACHMENT_MAX_CHARS,
    }))
}

pub fn parse_log_mastery_args(args: &Value) -> Result<LogMasteryRequest, String> {
    let explainer_id = required_nonempty_alias(args, &["explainer_id", "explainerId", "id"])?
        .trim()
        .to_string();
    let score = parse_f64_lenient(
        args.get("mastery_score")
            .or_else(|| args.get("masteryScore"))
            .or_else(|| args.get("score"))
            .or_else(|| args.get("mastery")),
    )
    .ok_or_else(|| "missing required number field 'mastery_score'".to_string())?;
    if !score.is_finite() {
        return Err("'mastery_score' must be finite".to_string());
    }
    let missed_concepts = args
        .get("missed_concepts")
        .or_else(|| args.get("missedConcepts"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .take(20)
                .collect()
        })
        .unwrap_or_default();

    let misconceptions = args
        .get("misconceptions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    let field = |keys: &[&str]| {
                        keys.iter()
                            .find_map(|k| v.get(*k).and_then(Value::as_str))
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    };
                    Some(MisconceptionNote {
                        concept: field(&["concept"])?,
                        wrong_belief: field(&["wrong_belief", "wrongBelief"])?,
                        correction: field(&["correction"])?,
                    })
                })
                .take(8)
                .collect()
        })
        .unwrap_or_default();

    let resolved_misconceptions = args
        .get("resolved_misconceptions")
        .or_else(|| args.get("resolvedMisconceptions"))
        .or_else(|| args.get("resolved_concepts"))
        .or_else(|| args.get("resolvedConcepts"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .take(20)
                .collect()
        })
        .unwrap_or_default();

    Ok(LogMasteryRequest {
        explainer_id,
        mastery_score: normalize_mastery_score(score),
        notes: optional_trimmed(args, "notes"),
        missed_concepts,
        misconceptions,
        resolved_misconceptions,
    })
}

fn required_nonempty_str<'a>(obj: &'a Value, key: &str) -> Result<&'a str, String> {
    let val = obj
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing required string field '{key}'"))?;
    if val.trim().is_empty() {
        return Err(format!("field '{key}' must not be empty"));
    }
    Ok(val)
}

fn required_nonempty_alias<'a>(obj: &'a Value, keys: &[&str]) -> Result<&'a str, String> {
    for &key in keys {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            if !val.trim().is_empty() {
                return Ok(val);
            }
        }
    }
    required_nonempty_str(obj, keys[0])
}

pub(crate) fn required_str(obj: &Value, key: &str, max_chars: usize) -> Result<String, String> {
    let raw = required_nonempty_str(obj, key)?.trim();
    Ok(truncate_chars(raw, max_chars))
}

pub(crate) fn optional_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(Value::as_str)
}

fn optional_str_alias<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|&k| obj.get(k).and_then(Value::as_str).filter(|s| !s.trim().is_empty()))
}

pub(crate) fn optional_trimmed(obj: &Value, key: &str) -> Option<String> {
    optional_str(obj, key)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(crate) fn optional_trimmed_alias(obj: &Value, keys: &[&str]) -> Option<String> {
    optional_str_alias(obj, keys).map(|s| s.trim().to_string())
}

fn parse_bool_lenient(val: Option<&Value>) -> Option<bool> {
    match val? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_u64().and_then(|v| match v {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }),
        _ => None,
    }
}

fn parse_u64_lenient(val: Option<&Value>) -> Option<u64> {
    match val? {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite() && *f >= 0.0 && f.fract() == 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn parse_f64_lenient(val: Option<&Value>) -> Option<f64> {
    match val? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(pct) = trimmed.strip_suffix('%') {
                pct.trim().parse::<f64>().ok().map(|v| v / 100.0)
            } else {
                trimmed.parse::<f64>().ok()
            }
        }
        _ => None,
    }
}

/// Normalizes mastery scores so percentage inputs like `75` become `0.75` instead of silently
/// clamping to `1.0` (100% mastered).
fn normalize_mastery_score(score: f64) -> f64 {
    if score > 1.0 && score <= 100.0 {
        (score / 100.0).clamp(0.0, 1.0)
    } else {
        score.clamp(0.0, 1.0)
    }
}


pub(crate) fn parse_tags(val: Option<&Value>) -> Vec<String> {
    let mut tags = Vec::new();
    match val {
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let clean = truncate_chars(s.trim(), limits::TAG_MAX);
                    if !clean.is_empty() && !tags.contains(&clean) {
                        tags.push(clean);
                    }
                    if tags.len() >= limits::TAGS_PER_EXPLAINER {
                        break;
                    }
                }
            }
        }
        Some(Value::String(raw)) => {
            for part in raw.split([',', ';']) {
                let clean = truncate_chars(part.trim(), limits::TAG_MAX);
                if !clean.is_empty() && !tags.contains(&clean) {
                    tags.push(clean);
                }
                if tags.len() >= limits::TAGS_PER_EXPLAINER {
                    break;
                }
            }
        }
        _ => {}
    }
    tags
}

pub(crate) fn normalize_slug(provided: Option<&str>, fallback_title: &str) -> String {
    if let Some(candidate) = provided.map(str::trim) {
        if is_slug(candidate) {
            return candidate.to_string();
        }
        if !candidate.is_empty() {
            return slugify(candidate);
        }
    }
    slugify(fallback_title)
}

const PASSAGE_CARD_LIMIT: usize = 8;
const PASSAGE_FRONT_MAX: usize = 200;
const PASSAGE_BACK_MAX: usize = 400;
const PASSAGE_HINT_MAX: usize = 120;

fn strip_truncation_footer(passage: &str) -> &str {
    match passage.rfind("\n\n[Truncated:") {
        Some(idx) => &passage[..idx],
        None => passage,
    }
}

fn clean_one_line(raw: &str, max_chars: usize) -> String {
    let collapsed = collapse_whitespace(raw);
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let clipped: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", clipped.trim_end())
}

/// Derives a concise flashcard deck title from a selected passage and optional source app name.
pub fn draft_flashcard_deck_title(passage: &str, source_app: Option<&str>) -> String {
    let body = strip_truncation_footer(passage);
    let first_line = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let collapsed = collapse_whitespace(first_line);
    if collapsed.is_empty() {
        return match source_app.map(str::trim).filter(|s| !s.is_empty()) {
            Some(app) => format!("{app} Flashcards"),
            None => "Study Flashcards".to_string(),
        };
    }
    let snippet: String = collapsed.chars().take(48).collect();
    let topic = if collapsed.chars().count() > 48 {
        format!("{}…", snippet.trim_end())
    } else {
        snippet
    };
    truncate_chars(&format!("Cards: {topic}"), limits::TITLE_MAX)
}

fn split_passage_sentences(paragraph: &str) -> Vec<String> {
    sentences(paragraph)
        .into_iter()
        .map(collapse_whitespace)
        .filter(|s| reading_len(s) >= 18)
        .collect()
}

fn is_generic_pronoun(subject: &str) -> bool {
    let first = subject
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        first.as_str(),
        "it" | "this" | "that" | "these" | "those" | "there" | "here" | "they" | "he" | "she" | "we"
    )
}

fn extract_definition_card(sentence: &str) -> Option<FlashcardInput> {
    for sep in [": ", " — ", " - "] {
        if let Some((term, def)) = sentence.split_once(sep) {
            let term = term.trim();
            let def = def.trim();
            let words = term.split_whitespace().count();
            if (1..=6).contains(&words) && term.chars().count() >= 2 && def.chars().count() >= 14 {
                return Some(FlashcardInput {
                    front: clean_one_line(&format!("What is {term}?"), PASSAGE_FRONT_MAX),
                    back: clean_one_line(def, PASSAGE_BACK_MAX),
                    hint: None,
                });
            }
        }
    }
    let lower = sentence.to_ascii_lowercase();
    for (pat, verb) in [
        (" refers to ", "does"),
        (" consists of ", "does"),
        (" is defined as ", "is"),
        (" means ", "does"),
        (" are ", "are"),
        (" is ", "is"),
    ] {
        if let Some(pos) = lower.find(pat) {
            let subject = sentence[..pos].trim();
            let predicate = sentence[pos + pat.len()..].trim();
            let words = subject.split_whitespace().count();
            if (1..=6).contains(&words)
                && !is_generic_pronoun(subject)
                && predicate.chars().count() >= 12
                && !subject.contains(',')
            {
                let front = if verb == "are" {
                    format!("What are {subject}?")
                } else if verb == "does" {
                    format!("What does {subject} mean?")
                } else {
                    format!("What is {subject}?")
                };
                return Some(FlashcardInput {
                    front: clean_one_line(&front, PASSAGE_FRONT_MAX),
                    back: clean_one_line(sentence, PASSAGE_BACK_MAX),
                    hint: None,
                });
            }
        }
    }
    None
}

fn extract_causal_card(sentence: &str) -> Option<FlashcardInput> {
    let lower = sentence.to_ascii_lowercase();
    if let Some(pos) = lower.find(" because ") {
        let effect = sentence[..pos].trim().trim_end_matches(',');
        let cause = sentence[pos + " because ".len()..].trim();
        if effect.chars().count() >= 12 && cause.chars().count() >= 10 {
            return Some(FlashcardInput {
                front: clean_one_line(&format!("Why is it true that {effect}?"), PASSAGE_FRONT_MAX),
                back: clean_one_line(sentence, PASSAGE_BACK_MAX),
                hint: None,
            });
        }
    }
    for conn in [" leads to ", " causes ", " results in ", " produces "] {
        if let Some(pos) = lower.find(conn) {
            let cause = sentence[..pos].trim();
            let effect = sentence[pos + conn.len()..].trim();
            if cause.chars().count() >= 6
                && cause.split_whitespace().count() <= 10
                && effect.chars().count() >= 8
            {
                return Some(FlashcardInput {
                    front: clean_one_line(&format!("What does {cause} lead to?"), PASSAGE_FRONT_MAX),
                    back: clean_one_line(sentence, PASSAGE_BACK_MAX),
                    hint: None,
                });
            }
        }
    }
    None
}

/// Gap candidates inside text written without spaces: runs of Han or Katakana (the content words;
/// Hiragana mostly carries particles) and Latin words such as `ATP`. A long Han run is a whole
/// clause, so only its opening is gapped.
fn unspaced_terms(token: &str) -> Vec<(usize, String)> {
    fn is_content(c: char) -> bool {
        matches!(c as u32, 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
    }
    let mut terms = Vec::new();
    let mut run = String::new();
    let mut latin = false;
    let mut flush = |run: &mut String, latin: bool| {
        let len = run.chars().count();
        let han_clause = !latin && len > 6 && run.chars().all(|c| !matches!(c as u32, 0x30A0..=0x30FF));
        let word = if han_clause { truncate_chars(run, 4) } else { run.clone() };
        let len = word.chars().count();
        if len >= if latin { 3 } else { 2 } && len <= 8 {
            terms.push((len, word));
        }
        run.clear();
    };
    for c in token.chars() {
        let is_latin = c.is_ascii_alphanumeric();
        if (is_content(c) && !latin) || (is_latin && (latin || run.is_empty())) {
            latin = is_latin;
            run.push(c);
        } else {
            flush(&mut run, latin);
            latin = is_latin;
            if is_content(c) || is_latin {
                run.push(c);
            }
        }
    }
    flush(&mut run, latin);
    terms
}

fn pick_cloze_card(sentence: &str, paragraph_index: usize) -> Option<FlashcardInput> {
    const STOP: &[&str] = &[
        "about", "above", "after", "again", "against", "because", "before", "between",
        "could", "during", "every", "first", "found", "great", "other", "should", "since",
        "small", "still", "study", "their", "there", "these", "thing", "think", "those",
        "through", "under", "using", "where", "which", "while", "would",
    ];
    let target = sentence
        .split_whitespace()
        .flat_map(|raw| {
            let clean = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
            if clean.chars().any(is_unspaced_script) {
                return unspaced_terms(clean);
            }
            let len = clean.chars().count();
            if len < 5 || STOP.contains(&clean.to_ascii_lowercase().as_str()) {
                return Vec::new();
            }
            let bonus = usize::from(clean.chars().next().is_some_and(char::is_uppercase));
            vec![(len + bonus * 2, clean.to_string())]
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, w)| w)?;

    let masked = sentence.replacen(&target, "______", 1);
    if masked == sentence {
        return None;
    }
    Some(FlashcardInput {
        front: clean_one_line(&format!("Complete the key concept: {masked}"), PASSAGE_FRONT_MAX),
        back: clean_one_line(&format!("{target} — {sentence}"), PASSAGE_BACK_MAX),
        hint: Some(clean_one_line(
            &format!("Paragraph {} key term", paragraph_index + 1),
            PASSAGE_HINT_MAX,
        )),
    })
}

fn push_passage_card(
    cards: &mut Vec<FlashcardInput>,
    seen_fronts: &mut Vec<String>,
    source_hint: Option<&str>,
    mut card: FlashcardInput,
) -> bool {
    if cards.len() >= PASSAGE_CARD_LIMIT {
        return false;
    }
    let key = card.front.to_ascii_lowercase();
    if seen_fronts.iter().any(|k| k == &key) {
        return false;
    }
    if card.hint.is_none() {
        card.hint = source_hint.map(str::to_string);
    }
    seen_fronts.push(key);
    cards.push(card);
    true
}

/// Builds a deterministic, zero-network flashcard draft from a selected passage.
pub fn draft_flashcards_from_passage(passage: &str, source_app: Option<&str>) -> Vec<FlashcardInput> {
    let body = strip_truncation_footer(passage).trim();
    if body.is_empty() {
        return Vec::new();
    }

    let source_hint = source_app
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|app| clean_one_line(&format!("From {app}"), PASSAGE_HINT_MAX));

    let paragraphs: Vec<&str> = body
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let paragraphs = if paragraphs.is_empty() {
        vec![body]
    } else {
        paragraphs
    };

    let mut cards: Vec<FlashcardInput> = Vec::new();
    let mut seen_fronts: Vec<String> = Vec::new();

    for (p_idx, para) in paragraphs.iter().enumerate() {
        let sentences = split_passage_sentences(para);
        let mut added_from_para = 0usize;
        for sentence in &sentences {
            if cards.len() >= PASSAGE_CARD_LIMIT || added_from_para >= 3 {
                break;
            }
            if let Some(card) = extract_definition_card(sentence)
                .or_else(|| extract_causal_card(sentence))
            {
                if push_passage_card(&mut cards, &mut seen_fronts, source_hint.as_deref(), card) {
                    added_from_para += 1;
                }
            }
        }
        if added_from_para == 0 {
            for sentence in &sentences {
                if let Some(card) = pick_cloze_card(sentence, p_idx) {
                    if push_passage_card(&mut cards, &mut seen_fronts, source_hint.as_deref(), card) {
                        break;
                    }
                }
            }
        }
    }

    if cards.is_empty() {
        push_passage_card(
            &mut cards,
            &mut seen_fronts,
            source_hint.as_deref(),
            FlashcardInput {
                front: clean_one_line(
                    &match source_app.map(str::trim).filter(|s| !s.is_empty()) {
                        Some(app) => format!("Key takeaway from {app} selection"),
                        None => "Key takeaway from selected passage".to_string(),
                    },
                    PASSAGE_FRONT_MAX,
                ),
                back: clean_one_line(body, PASSAGE_BACK_MAX),
                hint: None,
            },
        );
    }

    cards
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::locale::{resolve_locale, DEFAULT_LOCALE};

    #[test]
    fn thirteen_tool_schemas_are_sorted_and_complete() {
        let defs = tutor_tool_definitions();
        assert_eq!(defs.len(), 13);
        let names: Vec<&str> = defs.iter().map(|d| d.function.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "create_explainer",
                "create_flashcards",
                "create_quiz",
                "create_slideshow",
                "get_explainer",
                "inspect_attachment",
                "link_concepts",
                "load_skill",
                "log_mastery",
                "organize_library",
                "patch_explainer",
                "save_learner_profile",
                "search_library",
            ]
        );
        // Byte-identical across calls: the tool block is part of the cached request prefix.
        let again = serde_json::to_string(&tutor_tool_definitions()).unwrap();
        assert_eq!(serde_json::to_string(&defs).unwrap(), again);
        let load = defs.iter().find(|d| d.function.name == TOOL_LOAD_SKILL).unwrap();
        assert_eq!(load.function.parameters["properties"]["skill_id"]["type"], json!("string"));
        assert!(
            load.function.parameters["properties"]["skill_id"].get("enum").is_none(),
            "skill_id must stay a free string so hot-loaded skills and aliases are never blocked by a stale enum"
        );
        for id in ["packs", "sound", "kit", "coach", "material", "slideshow"] {
            assert!(
                load.function.description.contains(id),
                "load_skill description should dynamically enumerate '{id}': {}",
                load.function.description
            );
        }
    }

    #[test]
    fn quiz_and_flashcard_compilers_produce_clean_offline_html() {
        let quiz_html = compile_quiz_html(
            "Eigenvalues <Check>",
            "Verify geometric intuition.",
            Difficulty::Intermediate,
            &[QuizQuestionInput {
                prompt: "What stays invariant for an eigenvector?".to_string(),
                choices: vec!["Its span/direction".to_string(), "Its norm".to_string()],
                correct_index: 0,
                explanation: "A*v = lambda*v scales v along its span.".to_string(),
                concept: Some("eigenvectors".to_string()),
            }],
            DEFAULT_LOCALE,
        );
        let q_report = sanitize_explainer_html(&quiz_html);
        assert_eq!(q_report.total_stripped(), 0);
        assert!(!q_report.wrapped_fragment);
        assert!(q_report.errors.is_empty(), "{:?}", q_report.errors);
        assert!(q_report.html.contains("<didactum-quiz"));
        // One canonical bare array; the kit owns the element, so no inline re-definition.
        assert!(q_report.html.contains(
            r#"[{"answer":0,"concept":"eigenvectors","explanation":"A*v = lambda*v scales v along its span.","options":["Its span/direction","Its norm"],"q":"What stays invariant for an eigenvector?"}]"#
        ));
        assert!(!quiz_html.contains("customElements.define"));
        assert_eq!(q_report.html, quiz_html.trim(), "compiler output is already canonical");

        let deck_html = compile_flashcards_html(
            "Linear Algebra Core",
            &[FlashcardInput {
                front: "det(A) == 0 means?".to_string(),
                back: "A is singular (non-invertible).".to_string(),
                hint: Some("Think about volume scaling.".to_string()),
            }],
            DEFAULT_LOCALE,
        );
        let f_report = sanitize_explainer_html(&deck_html);
        assert_eq!(f_report.total_stripped(), 0);
        assert!(!f_report.wrapped_fragment);
        assert!(f_report.errors.is_empty(), "{:?}", f_report.errors);
        assert!(f_report.html.contains(
            r#"[{"back":"A is singular (non-invertible).","front":"det(A) == 0 means?","hint":"Think about volume scaling."}]"#
        ));
        assert!(!deck_html.contains("customElements.define"));
        assert_eq!(f_report.html, deck_html.trim());
        assert!(deck_html.contains("<html lang=\"en\" dir=\"ltr\">"));
    }

    #[test]
    fn compiled_pages_speak_the_learner_language_and_direction() {
        let card = FlashcardInput { front: "قطة".to_string(), back: "cat".to_string(), hint: None };
        let arabic = compile_flashcards_html("مفردات", &[card], resolve_locale("ar"));
        assert!(arabic.contains("<html lang=\"ar\" dir=\"rtl\">"), "{arabic}");
        assert!(arabic.contains("عدد البطاقات: 1") && !arabic.contains("Flip each card"), "{arabic}");
        let report = sanitize_explainer_html(&arabic);
        assert!(report.errors.is_empty() && report.total_stripped() == 0, "{:?}", report.errors);

        let question = QuizQuestionInput {
            prompt: "1+1?".to_string(),
            choices: vec!["2".to_string(), "3".to_string()],
            correct_index: 0,
            explanation: String::new(),
            concept: None,
        };
        let japanese = compile_quiz_html("算数", "", Difficulty::Advanced, &[question], resolve_locale("ja"));
        assert!(japanese.contains("<html lang=\"ja\" dir=\"ltr\">"));
        assert!(japanese.contains("クイズ · 上級"), "{japanese}");
    }

    #[test]
    fn the_sanitizer_tally_counts_stripped_references_and_refusals() {
        let cdn = ["https://", "cdn.example/x.js"].concat();
        let args = json!({
            "title": "Waves", "summary": "s", "kind": "cheatsheet",
            "html": format!("<!doctype html><html><body><script src=\"{cdn}\"></script><iframe src=\"x\"></iframe><p>ok</p></body></html>"),
        });
        let mut tally = None;
        assert!(parse_create_explainer_args_tallied(&args, &mut tally).is_ok());
        assert_eq!(tally, Some(SanitizerTally { kind: ExplainerKind::Cheatsheet, stripped: 2, rejected: false }));

        let broken = json!({
            "explainer_id": "x", "version_note": "v",
            "html": "<!doctype html><html><body><didactum-quiz><script type=\"application/json\">[{oops</script></didactum-quiz></body></html>",
        });
        let mut tally = None;
        assert!(parse_patch_explainer_args_tallied(&broken, &mut tally).is_err());
        assert_eq!(tally.map(|t| (t.stripped, t.rejected)), Some((0, true)), "a refusal is still counted");
    }

    #[test]
    fn broken_study_kit_markup_is_refused_before_saving_with_the_fix() {
        let args = json!({
            "title": "Waves", "summary": "s", "version_note": "v",
            "html": "<!doctype html><html><body><didactum-quiz><script type=\"application/json\">[{oops</script></didactum-quiz></body></html>",
        });
        let err = parse_create_explainer_args(&args).unwrap_err();
        assert!(err.contains("Nothing was saved") && err.contains("unparseable") && err.contains("Fix:"), "{err}");
        let patch = json!({ "explainer_id": "x", "version_note": "v", "html": args["html"] });
        assert!(parse_patch_explainer_args(&patch).is_err());

        // The same blob, repaired by the normalizer instead of refused.
        let wrapped = json!({
            "title": "Waves", "summary": "s",
            "html": "<section><didactum-quiz><script type=\"application/json\">{\"questions\":[{\"prompt\":\"Q?\",\"choices\":[\"a\",\"b\"],\"correctIndex\":1}]}</script></didactum-quiz></section>",
        });
        let (req, warnings) = parse_create_explainer_args(&wrapped).unwrap();
        assert!(req.html.contains(r#"[{"answer":1,"concept":"","explanation":"","options":["a","b"],"q":"Q?"}]"#));
        assert!(!warnings.is_empty());
    }

    #[test]
    fn log_mastery_carries_misconceptions_and_inspect_attachment_pages_through() {
        let req = parse_log_mastery_args(&json!({
            "explainer_id": "e1", "mastery_score": 0.4,
            "misconceptions": [
                {"concept": "Heat", "wrong_belief": "cold flows in", "correction": "heat flows out"},
                {"concept": "", "wrong_belief": "x", "correction": "y"}
            ],
            "resolved_misconceptions": ["m-1", "Momentum"]
        }))
        .unwrap();
        assert_eq!(req.misconceptions.len(), 1, "an entry missing a field is dropped");
        assert_eq!(req.misconceptions[0].wrong_belief, "cold flows in");
        assert_eq!(req.resolved_misconceptions, vec!["m-1", "Momentum"]);

        let att = crate::media::ProcessedAttachment {
            filename: "notes.pdf".into(),
            mime_type: "application/pdf".into(),
            kind: crate::media::AttachmentKind::Pdf,
            sha256: String::new(),
            byte_size: 1,
            extracted_text: Some("--- Page 1 ---\nalpha\n--- Page 2 ---\nbeta gamma\n--- Page 3 ---\ndelta".into()),
            page_count: Some(3),
            image_data_uris: vec![],
            normalized_bytes: None,
        };
        let page2 = inspect_attachment(std::slice::from_ref(&att), &json!({"page_from": 2, "page_to": 2})).unwrap();
        let text = page2["text"].as_str().unwrap();
        assert!(text.contains("beta") && !text.contains("alpha") && !text.contains("delta"));
        let hit = inspect_attachment(std::slice::from_ref(&att), &json!({"query": "GAMMA"})).unwrap();
        assert!(hit["text"].as_str().unwrap().contains("beta gamma"));
        assert!(inspect_attachment(&[], &json!({})).is_err());
        assert!(inspect_attachment(std::slice::from_ref(&att), &json!({"filename": "other.pdf"})).is_err());
    }

    #[test]
    fn save_learner_profile_requires_the_setup_answers_and_layers_over_defaults() {
        assert!(parse_save_learner_profile_args(&json!({ "who": "nurse" })).is_err());
        assert!(parse_save_learner_profile_args(&json!({ "exam_date": "next week" })).is_err());
        let date_only = parse_save_learner_profile_args(&json!({ "exam_date": "2026-12-26" })).unwrap();
        assert_eq!(date_only.exam_date.as_deref(), Some("2026-12-26"));
        let req = parse_save_learner_profile_args(
            &json!({ "who": "nurse", "location": "Dallas", "use_case": "boards", "level": "advanced" }),
        )
        .unwrap();
        let profile = req.into_profile();
        assert!(profile.configured);
        assert_eq!((profile.who.as_str(), profile.location.as_str(), profile.level.as_str()), ("nurse", "Dallas", "advanced"));
        assert_eq!(profile.language, "en");
    }

    #[test]
    fn create_explainer_kind_inference_preserves_explicit_kinds_and_promotes_lessons() {
        let plain_html = "<!doctype html><html><body><p>Balanced equations.</p></body></html>";

        // Explicit non-explainer kinds are NEVER overridden, even with "Lesson" in the title.
        for (raw_kind, expected) in [
            ("quiz", ExplainerKind::Quiz),
            ("flashcards", ExplainerKind::Flashcards),
            ("cheatsheet", ExplainerKind::Cheatsheet),
            ("lesson", ExplainerKind::Lesson),
        ] {
            let args = json!({
                "title": "Chemistry Lesson Review",
                "summary": "A lesson tutorial",
                "kind": raw_kind,
                "tags": ["lesson"],
                "html": "<didactum-perspectives><section data-label=\"Intuition\">A</section></didactum-perspectives>",
            });
            let (req, _) = parse_create_explainer_args(&args).unwrap();
            assert_eq!(req.kind, expected, "explicit kind={raw_kind} must be preserved");
        }

        // Explicit "explainer" without "lesson" stays Explainer (including partial-word lookalikes).
        for title in ["Wave Interference", "Interactive Optics Explainer", "Lessoning in Rhetoric", "Lesson Explainer"] {
            let args = json!({
                "title": title,
                "summary": "Interactive walkthrough of optics",
                "kind": "explainer",
                "html": plain_html,
            });
            let (req, _) = parse_create_explainer_args(&args).unwrap();
            assert_eq!(req.kind, ExplainerKind::Explainer, "title={title:?} must stay Explainer");
        }

        // Explicit "explainer" whose title or tags explicitly contains whole-word "lesson" promotes to Lesson.
        let mut tally = None;
        let (req, _) = parse_create_explainer_args_tallied(
            &json!({
                "title": "Interactive chemistry lesson on balancing chemical equations",
                "summary": "Hands-on stoichiometry lab",
                "kind": "explainer",
                "html": plain_html,
            }),
            &mut tally,
        )
        .unwrap();
        assert_eq!(req.kind, ExplainerKind::Lesson);
        assert_eq!(tally.map(|t| t.kind), Some(ExplainerKind::Lesson));

        let (req_tag, _) = parse_create_explainer_args(&json!({
            "title": "Balancing Chemical Equations",
            "summary": "Hands-on stoichiometry lab",
            "kind": "explainer",
            "tags": ["chemistry", "Lesson"],
            "html": plain_html,
        }))
        .unwrap();
        assert_eq!(req_tag.kind, ExplainerKind::Lesson);

        // Omitted (or unparseable) kind promotes on lesson HTML primitives or lesson text indicators.
        let deck_html = "<didactum-deck ratio=\"16:9\" theme=\"chalk\"><didactum-slide data-slide-id=\"intro\" data-title=\"Intro\" data-layout=\"hero\"><h1>Orbits</h1></didactum-slide></didactum-deck>";
        let stepper_html = "<didactum-stepper><section data-title=\"Step 1\">Start</section></didactum-stepper>";
        let perspectives_html = "<didactum-perspectives><section data-label=\"Intuition\">See it</section></didactum-perspectives>";
        for html in [deck_html, stepper_html, perspectives_html] {
            let (req, _) = parse_create_explainer_args(&json!({
                "title": "Orbits",
                "summary": "Visual model",
                "html": html,
            }))
            .unwrap();
            assert_eq!(req.kind, ExplainerKind::Lesson, "lesson HTML primitive must infer Lesson");
        }

        for (title, summary, tags) in [
            ("Crash Course in Linear Algebra", "Vectors and matrices", json!([])),
            ("Photosynthesis", "Step-by-step walkthrough of light reactions", json!([])),
            ("Cell Division", "Core biology concepts", json!(["biology", "tutorial"])),
            ("Module 4: Thermodynamics", "Entropy and heat", json!([])),
            ("Calculus Study Guide", "Limits and derivatives", json!([])),
        ] {
            let (req, _) = parse_create_explainer_args(&json!({
                "title": title,
                "summary": summary,
                "kind": "unknown-kind",
                "tags": tags,
                "html": plain_html,
            }))
            .unwrap();
            assert_eq!(req.kind, ExplainerKind::Lesson, "omitted/unknown kind with {title:?} must infer Lesson");
        }

        // Omitted kind with quiz/flashcards/cheatsheet indicators does NOT promote to Lesson.
        for (title, summary, tags) in [
            ("Lesson 1 Quiz", "Check your knowledge", json!([])),
            ("Tutorial Flashcards", "Active recall deck", json!([])),
            ("Module 2 Cheatsheet", "Quick formulas", json!([])),
            ("Wave Interference", "Interactive wave demo", json!(["physics"])),
        ] {
            let (req, _) = parse_create_explainer_args(&json!({
                "title": title,
                "summary": summary,
                "tags": tags,
                "html": plain_html,
            }))
            .unwrap();
            assert_eq!(req.kind, ExplainerKind::Explainer, "{title:?} must remain Explainer");
        }
    }

    #[test]
    fn organize_library_parses_all_eight_actions_and_stays_backwards_compatible() {
        // Schema check: organize_library stays in the 12-tool list with required=[] and sorted properties.
        let defs = tutor_tool_definitions();
        let org = defs
            .iter()
            .find(|d| d.function.name == TOOL_ORGANIZE_LIBRARY)
            .unwrap();
        assert_eq!(org.function.parameters["required"], json!([]));
        let props: Vec<&str> = org.function.parameters["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            props,
            vec![
                "action",
                "difficulty",
                "explainer_id",
                "kind",
                "new_name",
                "pinned",
                "subject",
                "subject_color",
                "subject_icon",
                "summary",
                "tags",
                "title",
                "topic",
            ]
        );
        assert_eq!(
            org.function.parameters["properties"]["action"]["enum"],
            json!([
                "list",
                "update_item",
                "delete_item",
                "create_subject",
                "rename_subject",
                "delete_subject",
                "rename_topic",
                "delete_topic"
            ])
        );

        // 1. Backwards-compatible call omitting action defaults to update_item and requires explainer_id.
        let legacy = parse_organize_library_args(&json!({
            "explainer_id": "fourier-1",
            "subject": "Physics",
            "topic": "Waves",
            "tags": ["fourier", "dsp"],
            "pinned": true,
            "subject_color": "#44aa99",
            "subject_icon": "wave"
        }))
        .unwrap();
        assert_eq!(legacy.action, OrganizeLibraryAction::UpdateItem);
        assert_eq!(legacy.explainer_id.as_deref(), Some("fourier-1"));
        assert_eq!(legacy.subject_name.as_deref(), Some("Physics"));
        assert_eq!(legacy.topic_name.as_deref(), Some("Waves"));
        assert_eq!(legacy.tags.as_deref(), Some(&["fourier".to_string(), "dsp".to_string()][..]));
        assert_eq!(legacy.pinned, Some(true));
        assert!(parse_organize_library_args(&json!({})).unwrap_err().contains("explainer_id"));

        // 2. Explicit update_item with reclassify, rename, summary, difficulty, and empty-string clearing.
        let update = parse_organize_library_args(&json!({
            "action": "update_item",
            "explainer_id": "exp-1",
            "title": "Stoichiometry Lab",
            "summary": "Balanced equations workbench.",
            "kind": "lesson",
            "difficulty": "advanced",
            "subject": "",
            "topic": "   ",
            "pinned": false
        }))
        .unwrap();
        assert_eq!(update.action, OrganizeLibraryAction::UpdateItem);
        assert_eq!(update.title.as_deref(), Some("Stoichiometry Lab"));
        assert_eq!(update.summary.as_deref(), Some("Balanced equations workbench."));
        assert_eq!(update.kind, Some(ExplainerKind::Lesson));
        assert_eq!(update.difficulty, Some(Difficulty::Advanced));
        assert_eq!(update.subject_name.as_deref(), Some(""));
        assert_eq!(update.topic_name.as_deref(), Some(""));
        assert!(parse_organize_library_args(&json!({"action": "update_item", "explainer_id": "x", "kind": "podcast"})).is_err());
        assert!(parse_organize_library_args(&json!({"action": "update_item", "explainer_id": "x", "difficulty": "godmode"})).is_err());

        // 3. list (with and without filters).
        let list_all = parse_organize_library_args(&json!({"action": "list"})).unwrap();
        assert_eq!(list_all.action, OrganizeLibraryAction::List);
        assert_eq!((list_all.subject_name, list_all.topic_name, list_all.kind), (None, None, None));
        let list_filtered = parse_organize_library_args(&json!({
            "action": "list",
            "subject": "Chemistry",
            "topic": "Stoichiometry",
            "kind": "quiz"
        }))
        .unwrap();
        assert_eq!(list_filtered.subject_name.as_deref(), Some("Chemistry"));
        assert_eq!(list_filtered.topic_name.as_deref(), Some("Stoichiometry"));
        assert_eq!(list_filtered.kind, Some(ExplainerKind::Quiz));

        // 4. delete_item.
        let del_item = parse_organize_library_args(&json!({"action": "delete_item", "explainer_id": "old-draft"})).unwrap();
        assert_eq!(del_item.action, OrganizeLibraryAction::DeleteItem);
        assert_eq!(del_item.explainer_id.as_deref(), Some("old-draft"));
        assert!(parse_organize_library_args(&json!({"action": "delete_item"})).unwrap_err().contains("explainer_id"));

        // 5. create_subject.
        let create_sub = parse_organize_library_args(&json!({
            "action": "create_subject",
            "subject": "Astrophysics",
            "topic": "Exoplanets",
            "subject_color": "#88ccff",
            "subject_icon": "sparkles"
        }))
        .unwrap();
        assert_eq!(create_sub.action, OrganizeLibraryAction::CreateSubject);
        assert_eq!(create_sub.subject_name.as_deref(), Some("Astrophysics"));
        assert_eq!(create_sub.topic_name.as_deref(), Some("Exoplanets"));
        assert!(parse_organize_library_args(&json!({"action": "create_subject"})).unwrap_err().contains("subject"));

        // 6. rename_subject.
        let rename_sub = parse_organize_library_args(&json!({
            "action": "rename_subject",
            "subject": "Chem",
            "new_name": "Chemistry"
        }))
        .unwrap();
        assert_eq!(rename_sub.action, OrganizeLibraryAction::RenameSubject);
        assert_eq!(rename_sub.subject_name.as_deref(), Some("Chem"));
        assert_eq!(rename_sub.new_name.as_deref(), Some("Chemistry"));
        assert!(parse_organize_library_args(&json!({"action": "rename_subject", "subject": "Chem"})).unwrap_err().contains("new_name"));

        // 7. delete_subject.
        let del_sub = parse_organize_library_args(&json!({"action": "delete_subject", "subject": "Temp"})).unwrap();
        assert_eq!(del_sub.action, OrganizeLibraryAction::DeleteSubject);
        assert_eq!(del_sub.subject_name.as_deref(), Some("Temp"));
        assert!(parse_organize_library_args(&json!({"action": "delete_subject"})).unwrap_err().contains("subject"));

        // 8. rename_topic & delete_topic.
        let rename_top = parse_organize_library_args(&json!({
            "action": "rename_topic",
            "subject": "Physics",
            "topic": "Waves",
            "new_name": "Optics & Waves"
        }))
        .unwrap();
        assert_eq!(rename_top.action, OrganizeLibraryAction::RenameTopic);
        assert_eq!(rename_top.subject_name.as_deref(), Some("Physics"));
        assert_eq!(rename_top.topic_name.as_deref(), Some("Waves"));
        assert_eq!(rename_top.new_name.as_deref(), Some("Optics & Waves"));
        assert!(parse_organize_library_args(&json!({"action": "rename_topic", "topic": "Waves"})).unwrap_err().contains("new_name"));

        let del_top = parse_organize_library_args(&json!({"action": "delete_topic", "topic": "Waves"})).unwrap();
        assert_eq!(del_top.action, OrganizeLibraryAction::DeleteTopic);
        assert_eq!(del_top.topic_name.as_deref(), Some("Waves"));
        assert!(parse_organize_library_args(&json!({"action": "delete_topic"})).unwrap_err().contains("topic"));

        // Unknown action is refused with the valid action list.
        let bad_action = parse_organize_library_args(&json!({"action": "nuke_all"})).unwrap_err();
        assert!(bad_action.contains("unknown action 'nuke_all'") && bad_action.contains("delete_topic"), "{bad_action}");
    }

    #[test]
    fn search_library_allows_empty_query_with_or_without_filters() {
        for filtered in [
            json!({"query": "", "subject": "Physics"}),
            json!({"query": "", "topic": "Waves"}),
            json!({"query": "", "kind": "lesson"}),
            json!({"query": "", "tag": "slideshow"}),
            json!({"query": "", "pinned_only": true}),
            json!({"query": "", "due_only": true}),
            json!({"query": "", "max_mastery": 0.5}),
            json!({"subject": "Chemistry"}),
        ] {
            let parsed = parse_search_library_args(&filtered).expect("filtered empty query must pass");
            assert_eq!(parsed.q, "");
        }

        // Unfiltered blank queries cleanly list recent library items (bounded to 20 by default)
        // instead of throwing a tool error when a model calls search_library({}).
        for unfiltered in [json!({"query": ""}), json!({"query": "   "}), json!({})] {
            let parsed =
                parse_search_library_args(&unfiltered).expect("unfiltered blank query must pass");
            assert_eq!(parsed.q, "");
            assert_eq!(parsed.limit, Some(20));
        }
        assert_eq!(
            parse_search_library_args(&json!({"limit": 5})).unwrap().limit,
            Some(5)
        );
        assert_eq!(
            parse_search_library_args(&json!({"query": "eigenvalues"})).unwrap().q,
            "eigenvalues"
        );
        // Common LLM aliases ("q", "search", camelCase/stringified filters) must work seamlessly.
        let alias_search = parse_search_library_args(&json!({
            "q": "fourier",
            "pinnedOnly": "true",
            "maxMastery": "60%",
            "limit": "10"
        }))
        .unwrap();
        assert_eq!(alias_search.q, "fourier");
        assert!(alias_search.pinned_only);
        assert_eq!(alias_search.max_mastery, Some(0.6));
        assert_eq!(alias_search.limit, Some(10));
    }

    #[test]
    fn tool_parsers_handle_llm_aliases_null_tags_and_percentage_mastery() {
        // 1. patch_explainer with "tags": null MUST NOT wipe existing tags (stays None) and defaults version_note.
        let (patch, _) = parse_patch_explainer_args(&json!({
            "id": "exp-1",
            "html": "<!doctype html><html><body><h1>Updated</h1></body></html>",
            "tags": null
        }))
        .expect("patch with id alias, null tags, and omitted version_note must parse");
        assert_eq!(patch.explainer_id, "exp-1");
        assert_eq!(patch.tags, None);
        assert_eq!(patch.version_note, "Updated lesson");

        // 2. create_quiz accepts q/options/answer letter and omitted explanation.
        let quiz = parse_create_quiz_args(
            &json!({
                "title": "Quick Check",
                "questions": [{
                    "q": "What is 2 + 2?",
                    "options": ["3", "4", "5"],
                    "answer": "B"
                }]
            }),
            protocol::locale::DEFAULT_LOCALE,
        )
        .expect("create_quiz with q/options/answer letter must parse");
        assert_eq!(quiz.questions[0].correct_index, 1);

        // 3. log_mastery normalizes 0..100 percentages instead of clamping 75 to 1.0 (100%).
        let m1 = parse_log_mastery_args(&json!({"id": "exp-1", "score": 75})).unwrap();
        assert!((m1.mastery_score - 0.75).abs() < 1e-6);
        let m2 = parse_log_mastery_args(&json!({"explainerId": "exp-1", "masteryScore": "80%"})).unwrap();
        assert!((m2.mastery_score - 0.80).abs() < 1e-6);

        // 4. load_skill lists on empty {} and matches underscore aliases ("visual_explainer").
        let listed = execute_load_skill(&json!({})).unwrap();
        assert_eq!(listed["ok"], json!(true));
        let skill = execute_load_skill(&json!({"skill": "visual_explainer"})).unwrap();
        assert_eq!(skill["ok"], json!(true));
    }

    #[test]
    fn repair_lesson_json_recovers_multiline_canvas_game_with_control_chars_and_js() {
        // Reproduces the real-world HTML5 <canvas> game payload where a model emits raw newlines,
        // tabs, JS regex escapes, unescaped quotes, and an embedded <didactum-quiz> JSON block.
        let malformed = "{\n  \"title\": \"Equation Defender: Solution Arcade\",\n  \"kind\": \"lesson\",\n  \"summary\": \"Arcade game for linear equation solution types\",\n  \"html\": \"<!doctype html>\n<html><body>\n<section class=\"dk-wide dk-lab dk-game\">\n<div class=\"dk-game-hud\"><span class=\"dk-stat\">Score <b id=\"sc\">0</b></span></div>\n<canvas id=\"c\" class=\"dk-canvas\" tabindex=\"0\"></canvas>\n<script>\nconst re = /\\d+x/g;\nconst msg = 'don\\'t miss';\nconsole.log(\"wave 1\");\n</script>\n<didactum-quiz><script type=\"application/json\">[{\"q\":\"5x = 2(x+6)?\",\"options\":[\"One\",\"None\",\"Infinite\"],\"answer\":0,\"explanation\":\"3x=12 so x=4.\"}]</script></didactum-quiz>\n</section></body></html>\",\n  \"versionNote\": \"Initial arcade release\",\n  \"tags\": [\"algebra\", \"arcade-game\",],\n}";
        assert!(serde_json::from_str::<Value>(malformed).is_err());

        let repaired = repair_lesson_json(malformed);
        let parsed: Value = serde_json::from_str(&repaired)
            .unwrap_or_else(|e| panic!("repaired game JSON must parse cleanly: {e}\n{repaired}"));
        assert_eq!(parsed["title"], json!("Equation Defender: Solution Arcade"));
        assert_eq!(parsed["versionNote"], json!("Initial arcade release"));
        let html = parsed["html"].as_str().expect("html string");
        assert!(html.contains("dk-game-hud"));
        assert!(html.contains("<didactum-quiz>"));

        let (req, _) = parse_create_explainer_args(&parsed).expect("repaired game explainer must validate");
        assert_eq!(req.kind, ExplainerKind::Lesson);
    }

    #[test]
    fn passage_flashcard_drafter_extracts_cards_from_three_paragraphs_offline() {
        let passage = "Chloroplasts are organelles that conduct photosynthesis in plant cells.\n\n\
            Light-dependent reactions capture solar energy because chlorophyll absorbs red and blue wavelengths.\n\n\
            The Calvin cycle fixes carbon dioxide into three-carbon sugars inside the stroma.\n\n\
            [Truncated: kept 32000 of 40000 characters (8000 omitted)]";

        let cards = draft_flashcards_from_passage(passage, Some("Preview"));
        assert!(cards.len() >= 3 && cards.len() <= PASSAGE_CARD_LIMIT, "cards={cards:?}");
        assert!(cards.iter().any(|c| c.front.contains("Chloroplasts")));
        assert!(!cards.iter().any(|c| c.front.contains("Truncated") || c.back.contains("Truncated")));
        assert_eq!(cards[0].hint.as_deref(), Some("From Preview"));

        let title = draft_flashcard_deck_title(passage, Some("Preview"));
        assert!(title.starts_with("Cards: Chloroplasts"));
    }

    #[test]
    fn passage_flashcards_come_from_real_sentences_in_japanese_arabic_and_hindi() {
        let passages = [
            (
                "ja",
                "光合成は植物が光エネルギーを使って二酸化炭素と水から糖を作る反応です。この反応は葉緑体で行われます。\n\n\
                 細胞膜はリン脂質の二重層でできています。膜には物質の出入りを調節する働きがあります。\n\n\
                 ミトコンドリアは細胞の中でエネルギーを作り出す器官です。呼吸によってATPが生成されます。",
            ),
            (
                "ar",
                "تحول النباتات الطاقة الضوئية إلى طاقة كيميائية داخل البلاستيدات الخضراء. تحدث هذه العملية في الأوراق.\n\n\
                 يتكون الغشاء الخلوي من طبقة مزدوجة من الدهون الفوسفورية. ينظم الغشاء دخول المواد وخروجها.\n\n\
                 تنتج الميتوكوندريا الطاقة اللازمة لنشاط الخلية. يتم تخزين هذه الطاقة في جزيئات خاصة.",
            ),
            (
                "hi",
                "पौधे प्रकाश ऊर्जा को रासायनिक ऊर्जा में बदलते हैं। यह प्रक्रिया पत्तियों के हरित लवक में होती है।\n\n\
                 कोशिका झिल्ली वसा की दोहरी परत से बनी होती है। यह झिल्ली पदार्थों के आने जाने को नियंत्रित करती है।\n\n\
                 माइटोकॉन्ड्रिया कोशिका के लिए ऊर्जा उत्पन्न करता है। यह ऊर्जा विशेष अणुओं में संचित होती है।",
            ),
        ];
        for (code, passage) in passages {
            let cards = draft_flashcards_from_passage(passage, None);
            assert!(cards.len() >= 3, "{code}: {cards:?}");
            for card in &cards {
                let context = card.front.replace("______", "");
                assert!(card.front.contains("______"), "{code}: {card:?}");
                assert!(context.chars().count() > 40, "{code}: the cloze kept no sentence around the gap: {card:?}");
            }
        }
    }

    #[test]
    fn cognitive_parameter_order_puts_planning_fields_before_payloads_and_drops_dead_profile_fields() {
        let defs = tutor_tool_definitions();
        let raw = serde_json::to_string(&defs).unwrap();

        for (tool_name, before, after) in [
            (TOOL_CREATE_EXPLAINER, &["title", "summary", "difficulty"][..], "html"),
            (TOOL_CREATE_FLASHCARDS, &["title", "subject"][..], "cards"),
            (TOOL_CREATE_QUIZ, &["title", "summary", "difficulty"][..], "questions"),
            (TOOL_CREATE_SLIDESHOW, &["title", "summary", "difficulty"][..], "slides"),
        ] {
            let def = defs.iter().find(|d| d.function.name == tool_name).unwrap();
            let tool_json = serde_json::to_string(def).unwrap();
            let after_pos = tool_json
                .find(&format!("\"{after}\":{{"))
                .unwrap_or_else(|| panic!("{tool_name}: missing {after}"));
            for field in before {
                let field_pos = tool_json
                    .find(&format!("\"{field}\":{{"))
                    .unwrap_or_else(|| panic!("{tool_name}: missing {field}"));
                assert!(
                    field_pos < after_pos,
                    "{tool_name}: expected `{field}` before `{after}` in serialized schema"
                );
            }
            assert!(raw.contains(tool_name));
        }

        // `save_learner_profile` drops dead `risk` and `sources` fields.
        let prof = defs
            .iter()
            .find(|d| d.function.name == TOOL_SAVE_LEARNER_PROFILE)
            .unwrap();
        let props = prof.function.parameters["properties"].as_object().unwrap();
        assert!(!props.contains_key("risk"), "dead `risk` field must be removed");
        assert!(!props.contains_key("sources"), "dead `sources` field must be removed");
    }

    #[test]
    fn test_compiled_kinds_escape_model_text_and_use_only_kit_elements() {
        use protocol::locale::DEFAULT_LOCALE;
        use protocol::markup::{attr_value, find_tag_end, parse_attrs, parse_start_tag, raw_element_bounds};

        let xss = r#"Intro <script>alert("xss")</script><img src=x onerror="alert(1)"> end"#;
        let notebook = compile_notebook_html(
            "Derivatives <script>bad()</script>",
            "Practice <img src=x onerror=alert(1)>",
            &[
                NotebookCell {
                    id: "intro".into(),
                    cell_type: "text".into(),
                    text: xss.into(),
                    ..Default::default()
                },
                NotebookCell {
                    id: "worked-1".into(),
                    cell_type: "worked".into(),
                    text: "Power rule <script>x</script>".into(),
                    steps: vec!["Bring down n <img onerror=alert(1)>".into()],
                    ..Default::default()
                },
                NotebookCell {
                    id: "try-1".into(),
                    cell_type: "try".into(),
                    text: "d/dx of x^3? <script>x</script>".into(),
                    answer: Some("3*x^2".into()),
                    tolerance: Some(0.01),
                    hint: Some("Multiply by 3 <img onerror=1>".into()),
                    why: Some("Power rule <script>x</script>".into()),
                    ..Default::default()
                },
                NotebookCell {
                    id: "plot-1".into(),
                    cell_type: "plot".into(),
                    expr: Some("a*x^2".into()),
                    params: Some(json!({"a": {"min": 1, "max": 5, "value": 2}})),
                    ..Default::default()
                },
                NotebookCell {
                    id: "check-1".into(),
                    cell_type: "check".into(),
                    text: "Derivative of x^2?".into(),
                    choices: vec!["2x".into(), "x".into()],
                    answer: Some("0".into()),
                    why: Some("2 * x^(2-1)".into()),
                    ..Default::default()
                },
                NotebookCell {
                    id: "code-1".into(),
                    cell_type: "code".into(),
                    text: "Python <script>x</script>".into(),
                    code: Some("def f(x): return 2*x # </script>".into()),
                    lang: Some("python".into()),
                    steps: vec!["Returns slope <img onerror=1>".into()],
                    ..Default::default()
                },
                NotebookCell {
                    id: "explain-1".into(),
                    cell_type: "explain".into(),
                    text: "Show your steps <img onerror=1>".into(),
                    ..Default::default()
                },
            ],
            DEFAULT_LOCALE,
        );

        let test_page = compile_test_html(
            "Calculus Check <script>bad()</script>",
            "Cold check <img onerror=1>",
            Some(15),
            &[TestQuestion {
                question_type: Some("choice".into()),
                concept: Some("power rule".into()),
                prompt: format!("Compute d/dx(x^2): {xss}"),
                choices: vec!["2x".into(), "x^2".into()],
                correct_index: Some(0),
                explanation: Some(format!("Why: {xss}")),
                points: Some(1),
                ..Default::default()
            }],
            DEFAULT_LOCALE,
        );

        let sheet = compile_cheatsheet_html(
            "Calculus Reference <script>bad()</script>",
            "One page <img onerror=1>",
            &[CheatSection {
                title: format!("Rules {xss}"),
                items: vec![CheatItem {
                    term: format!("Power rule {xss}"),
                    text: format!("d/dx x^n = n x^(n-1) {xss}"),
                    trap: Some(format!("Forgetting -1 {xss}")),
                }],
            }],
            DEFAULT_LOCALE,
        );

        assert!(notebook.contains("<didactum-stepper>"));
        assert!(notebook.contains("<didactum-solve "));
        assert!(notebook.contains("<didactum-plot "));
        assert!(notebook.contains("<didactum-quiz>"));
        assert!(notebook.contains("<didactum-scratchpad "));
        assert!(test_page.contains("<didactum-test "));
        assert!(test_page.contains("data-minutes=\"15\""));
        assert!(sheet.contains("<section class=\"dk-sheet\">"));
        assert!(sheet.contains("<dd class=\"dk-trap\">"));

        let allowed_custom = [
            "didactum-stepper",
            "didactum-solve",
            "didactum-plot",
            "didactum-quiz",
            "didactum-scratchpad",
            "didactum-test",
        ];

        for (label, page) in [("notebook", &notebook), ("test", &test_page), ("cheatsheet", &sheet)] {
            assert!(
                page.contains("<script type=\"application/json\" id=\"dk-source\">"),
                "{label}: missing dk-source"
            );
            let bytes = page.as_bytes();
            let len = bytes.len();
            let mut i = 0usize;
            while i < len {
                if bytes[i] != b'<' {
                    i += 1;
                    continue;
                }
                let tag_end = find_tag_end(page, i);
                let tag = &page[i..tag_end];
                if let Some((name, attrs_str, self_closing)) = parse_start_tag(tag) {
                    let lower = name.to_ascii_lowercase();
                    let attrs = parse_attrs(attrs_str);
                    for attr in &attrs {
                        assert!(
                            !attr.name.to_ascii_lowercase().starts_with("on"),
                            "{label}: unsafe event attribute {} on <{lower}>",
                            attr.name
                        );
                    }
                    if lower.contains('-') {
                        assert!(
                            allowed_custom.contains(&lower.as_str()),
                            "{label}: unexpected custom element <{lower}>"
                        );
                    }
                    if lower == "script" {
                        let script_type = attr_value(&attrs, &["type"]).unwrap_or("");
                        assert_eq!(
                            script_type.to_ascii_lowercase(),
                            "application/json",
                            "{label}: non-JSON <script> found: {tag}"
                        );
                        i = if self_closing {
                            tag_end
                        } else {
                            raw_element_bounds(page, tag_end, "script").1
                        };
                        continue;
                    }
                    if lower == "style" {
                        i = if self_closing {
                            tag_end
                        } else {
                            raw_element_bounds(page, tag_end, "style").1
                        };
                        continue;
                    }
                }
                i = tag_end;
            }
        }
    }
}
