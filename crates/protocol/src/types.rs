use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExplainerKind {
    Lesson,
    Quiz,
    Flashcards,
    Explainer,
    Cheatsheet,
    Board,
    Slideshow,
    Notebook,
    Test,
}

impl ExplainerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Lesson => "lesson",
            Self::Quiz => "quiz",
            Self::Flashcards => "flashcards",
            Self::Explainer => "explainer",
            Self::Cheatsheet => "cheatsheet",
            Self::Board => "board",
            Self::Slideshow => "slideshow",
            Self::Notebook => "notebook",
            Self::Test => "test",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace(['-', ' '], "_").as_str() {
            "lesson" => Some(Self::Lesson),
            "quiz" => Some(Self::Quiz),
            "flashcards" | "flashcard" | "cards" | "deck" => Some(Self::Flashcards),
            "explainer" | "interactive" => Some(Self::Explainer),
            "cheatsheet" | "cheat_sheet" | "summary" | "reference" => Some(Self::Cheatsheet),
            "board" => Some(Self::Board),
            "slideshow" => Some(Self::Slideshow),
            "notebook" => Some(Self::Notebook),
            "test" => Some(Self::Test),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Introductory,
    Intermediate,
    Advanced,
}

impl Difficulty {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Introductory => "introductory",
            Self::Intermediate => "intermediate",
            Self::Advanced => "advanced",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "introductory" | "beginner" | "easy" => Self::Introductory,
            "advanced" | "hard" => Self::Advanced,
            _ => Self::Intermediate,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subject {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub color: String,
    pub icon: String,
    pub sort_order: i64,
    pub explainer_count: i64,
    pub topics: Vec<Topic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Topic {
    pub id: String,
    pub subject_id: String,
    pub slug: String,
    pub name: String,
    pub sort_order: i64,
    pub explainer_count: i64,
    pub mastery_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainerSummary {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub kind: ExplainerKind,
    pub difficulty: Difficulty,
    pub summary: String,
    pub subject_id: Option<String>,
    pub subject_name: Option<String>,
    pub subject_color: Option<String>,
    pub topic_id: Option<String>,
    pub topic_name: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
    pub mastery_score: f64,
    pub current_version: i64,
    pub due_cards: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_studied_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainerDetail {
    #[serde(flatten)]
    pub summary: ExplainerSummary,
    pub state: Value,
    pub state_revision: i64,
    pub store: Value,
    pub versions: Vec<ExplainerVersion>,
    pub links: Vec<ExplainerLink>,
    pub flashcards: Vec<Flashcard>,
    pub recent_quizzes: Vec<QuizAttempt>,
    pub origin_chat: Option<ArtifactOriginChat>,
}

/// The chat, and the reply in it, that made this artifact (or the first chat that opened it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactOriginChat {
    pub conversation_id: String,
    pub conversation_title: String,
    pub message_id: Option<String>,
}

/// A bounded slice of one past chat, as plain text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationWindow {
    pub conversation_id: String,
    pub title: String,
    pub total_messages: usize,
    pub messages: Vec<ConversationTurn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTurn {
    pub id: String,
    pub role: String,
    pub timestamp: i64,
    pub text: String,
    pub artifacts: Vec<ConversationArtifact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationArtifact {
    pub explainer_id: String,
    pub title: String,
    pub kind: ExplainerKind,
}

/// One past chat that matched a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMatch {
    pub conversation_id: String,
    pub title: String,
    pub updated_at: i64,
    pub message_id: Option<String>,
    pub snippet: String,
    pub linked_explainers: Vec<ConversationArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainerVersion {
    pub version: i64,
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrailOrigin {
    Made,
    Opened,
}

impl TrailOrigin {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Made => "made",
            Self::Opened => "opened",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "opened" => Self::Opened,
            _ => Self::Made,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrailEntry {
    pub id: String,
    pub conversation_id: String,
    pub seq: i64,
    pub explainer_id: String,
    pub slug: String,
    pub title: String,
    pub kind: ExplainerKind,
    pub version: i64,
    pub current_version: i64,
    pub origin: TrailOrigin,
    pub message_id: Option<String>,
    pub deleted: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRelation {
    Prerequisite,
    Related,
    NextStep,
    DeepDive,
}

impl LinkRelation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Prerequisite => "prerequisite",
            Self::Related => "related",
            Self::NextStep => "next_step",
            Self::DeepDive => "deep_dive",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "prerequisite" | "prereq" => Self::Prerequisite,
            "next_step" | "nextstep" | "next" => Self::NextStep,
            "deep_dive" | "deepdive" | "deeper" => Self::DeepDive,
            _ => Self::Related,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainerLink {
    pub source_id: String,
    pub target_id: String,
    pub target_slug: String,
    pub target_title: String,
    pub target_kind: ExplainerKind,
    pub target_mastery: f64,
    pub relation: LinkRelation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    All,
    Explainers,
    Flashcards,
    Messages,
    Attachments,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    pub q: String,
    pub scope: Option<SearchScope>,
    pub subject: Option<String>,
    pub topic: Option<String>,
    pub kind: Option<ExplainerKind>,
    pub tag: Option<String>,
    pub due_only: bool,
    pub pinned_only: bool,
    pub max_mastery: Option<f64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub hit_type: String,
    pub id: String,
    pub explainer_id: Option<String>,
    pub conversation_id: Option<String>,
    pub slug: Option<String>,
    pub title: String,
    pub snippet: String,
    pub subject_name: Option<String>,
    pub topic_name: Option<String>,
    pub kind: Option<ExplainerKind>,
    pub tags: Vec<String>,
    pub mastery_score: Option<f64>,
    pub rank: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Flashcard {
    pub id: String,
    pub explainer_id: String,
    pub explainer_title: Option<String>,
    pub front: String,
    pub back: String,
    pub hint: Option<String>,
    pub ease_factor: f64,
    pub interval_days: i64,
    pub repetitions: i64,
    pub lapses: i64,
    pub due_at: i64,
    pub last_reviewed_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlashcardRating {
    Again = 1,
    Hard = 2,
    Good = 3,
    Easy = 4,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuizAttempt {
    pub id: String,
    pub explainer_id: String,
    pub score: f64,
    pub correct_count: i64,
    pub total_count: i64,
    pub missed_concepts: Vec<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyStats {
    pub total_explainers: i64,
    pub total_subjects: i64,
    pub total_flashcards: i64,
    pub due_flashcards: i64,
    pub average_mastery: f64,
    pub total_quizzes_taken: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub id: String,
    pub title: String,
    pub subject_id: Option<String>,
    pub active_explainer_id: Option<String>,
    pub message_count: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletedItemKind {
    Explainer,
    Conversation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletedItem {
    pub item_type: DeletedItemKind,
    pub id: String,
    pub title: String,
    pub kind: Option<ExplainerKind>,
    pub summary: String,
    pub subject_name: Option<String>,
    pub subject_color: Option<String>,
    pub topic_name: Option<String>,
    pub item_count: i64,
    pub deleted_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRecord {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub explainer_id: Option<String>,
    pub ok: bool,
    /// The background build this `make` queued. `id` stays the tool call's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
}

/// Where a background lesson build stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    Queued,
    Building,
    Saving,
    Done,
    Failed,
    Cancelled,
}

impl BuildState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Building => "building",
            Self::Saving => "saving",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(Self::Queued),
            "building" => Some(Self::Building),
            "saving" => Some(Self::Saving),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Not finished one way or another.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Building | Self::Saving)
    }
}

/// One background build as the app shows it. Never carries error text: that stays in the row
/// and the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LessonBuildView {
    pub id: String,
    pub conversation_id: String,
    pub message_id: Option<String>,
    pub kind: String,
    pub title: String,
    pub state: BuildState,
    pub explainer_id: Option<String>,
    pub version: Option<i64>,
    pub is_update: bool,
    pub summary: Option<String>,
    pub retryable: bool,
    pub started_ms: Option<i64>,
    /// Live only, never stored: `researching`, `drafting` or `checking`.
    pub phase: Option<String>,
    /// Live only, never stored: headings written so far.
    pub outline: Vec<String>,
    /// Live only, never stored: questions, cards or slides written so far.
    pub items: u32,
    /// Order views by `rev` first, then `tick`.
    pub rev: i64,
    pub tick: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRecord {
    pub id: String,
    pub conversation_id: Option<String>,
    pub message_id: Option<String>,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: i64,
    pub sha256: String,
    pub storage_path: String,
    pub extracted_text: Option<String>,
    pub page_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourcePageWork {
    pub page: i64,
    pub notes: String,
    pub ink_strokes: Vec<Vec<[f64; 2]>>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceLessonLink {
    pub attachment_id: String,
    pub page: i64,
    pub explainer_id: String,
    pub explainer_slug: String,
    pub explainer_title: String,
    pub explainer_kind: ExplainerKind,
    pub explainer_mastery: f64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExplainerSourceLink {
    pub attachment_id: String,
    pub filename: String,
    pub page: i64,
    pub page_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceWorkState {
    pub attachment_id: String,
    pub last_page: i64,
    pub zoom: f64,
    pub has_view_state: bool,
    pub pages: Vec<SourcePageWork>,
    pub lessons: Vec<SourceLessonLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub id: String,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCallRecord>,
    pub attachments: Vec<AttachmentRecord>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareProfile {
    pub arch: String,
    pub is_apple_silicon: bool,
    pub macos_version: String,
    pub total_ram_gb: f64,
    pub recommended_ram_budget_gb: f64,
    pub free_disk_gb: f64,
    pub tier: String,
}

/// How much thinking a tutor model does for its size, lightest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    Fast,
    Balanced,
    Smart,
    Genius,
}

impl ModelTier {
    pub const ALL: [Self; 4] = [Self::Fast, Self::Balanced, Self::Smart, Self::Genius];
}

/// How a model sits in this Mac's memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFit {
    #[default]
    Great,
    Tight,
    /// This Mac has less than `min_ram_gb`.
    Needs,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogItem {
    pub id: String,
    pub display_name: String,
    pub repo_id: String,
    pub family: String,
    /// What the tutor is called when this model serves (`Gemma 4`), else the folder name.
    pub short_name: String,
    /// The family's brand name for grouping; empty for any other family.
    pub family_label: String,
    pub size_gb: f64,
    pub min_ram_gb: u32,
    pub supports_vision: bool,
    pub recommended_for_host: bool,
    /// The smartest model that fits this Mac's memory with nothing written to the SSD.
    #[serde(default)]
    pub deepest_for_host: bool,
    /// How fast it writes on this Mac: measured here or on Macs like it, else worked out.
    #[serde(default)]
    pub decode_tok_s: Option<f64>,
    /// What memory bandwidth alone allows, worked out.
    #[serde(default)]
    pub estimated_decode_tok_s: Option<f64>,
    /// `decode_tok_s` comes from real replies.
    #[serde(default)]
    pub speed_measured: bool,
    /// How capable it is, 1 to 5; 0 where nothing says.
    #[serde(default)]
    pub intelligence_grade: u8,
    /// How fast it writes on this Mac, 1 to 5; 0 where nothing says.
    #[serde(default)]
    pub speed_grade: u8,
    /// It writes at `product::FAST_BADGE_TOK_S` or more on this Mac.
    #[serde(default)]
    pub is_fast_badge: bool,
    /// Under two billion parameters on a Mac with memory for better: a fallback.
    #[serde(default)]
    pub tiny_for_host: bool,
    /// This Mac has less memory than `min_ram_gb`.
    #[serde(default)]
    pub short_of_ram: bool,
    pub fit_label: String,
    #[serde(default)]
    pub fit: ModelFit,
    /// The tier this model belongs to; `None` when neither its name nor its size says.
    #[serde(default)]
    pub tier: Option<ModelTier>,
    /// The tiers that resolve to this model on this Mac.
    #[serde(default)]
    pub tier_picks: Vec<ModelTier>,
    pub installed: bool,
    pub local_path: Option<String>,
    /// The folder of the copy on disk, `name` or `org/name` under the models folder. Deleting by
    /// it is unambiguous; `id` can be shared.
    #[serde(default)]
    pub local_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalEngineStatus {
    pub installed: bool,
    pub install_source: Option<String>,
    pub binary_path: Option<String>,
    #[serde(default)]
    pub local_engine_version: Option<String>,
    pub running: bool,
    pub loading: bool,
    pub offline_mode: bool,
    pub base_url: Option<String>,
    pub active_model: Option<String>,
    pub loaded_models: Vec<String>,
    /// Short name of the served model (`active_model`, else the first loaded one).
    #[serde(default)]
    pub served_model_name: Option<String>,
    pub hardware: HardwareProfile,
    pub last_error: Option<String>,
    /// It kept crashing, so it runs without its fastest paths until the learner asks for them.
    #[serde(default)]
    pub safe_mode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalEngineUpdateInfo {
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub managed_by_didactum: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KioskStatus {
    pub active: bool,
    pub has_password: bool,
    pub auto_enter: bool,
    pub locked_until_ms: Option<i64>,
    pub failed_attempts: u32,
    pub supported: bool,
}

/// One learner on a shared Mac. Machine-wide state (Kiosk Mode, the local engine, models, updates) is
/// never part of a profile; everything a learner studies is.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSummary {
    pub id: String,
    pub name: String,
    pub color: String,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Unix milliseconds.
    pub last_used_at: i64,
}

/// The profile registry, as stored in `<data_dir>/profiles.json` and returned by `profiles_list`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfilesState {
    pub active_profile_id: String,
    pub profiles: Vec<ProfileSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LearnerProfile {
    #[serde(default)]
    pub configured: bool,
    #[serde(default = "default_who")]
    pub who: String,
    #[serde(default = "default_location")]
    pub location: String,
    #[serde(default = "default_use_case")]
    pub use_case: String,
    #[serde(default = "default_level")]
    pub level: String,
    #[serde(default = "default_answer_length")]
    pub answer_length: String,
    #[serde(default = "default_sources")]
    pub sources: String,
    #[serde(default = "default_hates")]
    pub hates: String,
    #[serde(default = "default_risk")]
    pub risk: String,
    #[serde(default = "default_language")]
    pub language: String,
}

fn default_who() -> String {
    "a learner".to_string()
}
fn default_location() -> String {
    "unspecified".to_string()
}
fn default_use_case() -> String {
    "learning and building deep mastery".to_string()
}
fn default_level() -> String {
    "beginner".to_string()
}
fn default_answer_length() -> String {
    "short, 5 lines max".to_string()
}
fn default_sources() -> String {
    "official sites first".to_string()
}
fn default_hates() -> String {
    "generic answers, old info".to_string()
}
fn default_risk() -> String {
    "medium, balanced".to_string()
}
fn default_language() -> String {
    crate::locale::DEFAULT_LOCALE.code.to_string()
}

impl Default for LearnerProfile {
    fn default() -> Self {
        Self {
            configured: false,
            who: default_who(),
            location: default_location(),
            use_case: default_use_case(),
            level: default_level(),
            answer_length: default_answer_length(),
            sources: default_sources(),
            hates: default_hates(),
            risk: default_risk(),
            language: default_language(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallProgress {
    pub stage: String,
    pub message: String,
    pub percent: Option<f64>,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
    pub done: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TutorStreamEvent {
    ThinkingDelta {
        conversation_id: String,
        delta: String,
    },
    TextDelta {
        conversation_id: String,
        delta: String,
    },
    ToolStarted {
        conversation_id: String,
        tool_id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
    },
    ToolFinished {
        conversation_id: String,
        record: ToolCallRecord,
    },
    /// What is known so far of a tool call being written; every event carries the whole state.
    Drafting {
        conversation_id: String,
        draft_id: String,
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        outline: Vec<String>,
        #[serde(default)]
        items: u32,
    },
    StageOps {
        conversation_id: String,
        /// Serialized `stage::StageDelta` JSON payload (`{ stageId, seq, ir, frame, ops }`).
        delta: serde_json::Value,
        /// True when the active `<stage>` turn contains a bet/lie hold (`beat wait:ID` or `mark ID lie`).
        #[serde(default)]
        bet_gate: bool,
    },
    ExplainerUpdated {
        conversation_id: String,
        explainer_id: String,
        slug: String,
        version: i64,
    },
    LibraryChanged {
        conversation_id: String,
    },
    /// The turn is still at work and has nothing new to show.
    Heartbeat {
        conversation_id: String,
    },
    Done {
        conversation_id: String,
        message_id: String,
    },
    Error {
        conversation_id: String,
        message: String,
    },
}

/// Bootstrap payload injected into sandboxed explainer HTML as `window.__DIDACTUM__`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IframeBootstrap {
    pub protocol: u32,
    pub app_origins: Vec<String>,
    pub explainer_id: String,
    pub slug: String,
    pub version: i64,
    pub theme: String,
    #[serde(default = "default_skin")]
    pub skin: String,
    pub state: Value,
    pub store: Value,
    /// BCP 47 language tag the explainer should render in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// Text direction, `ltr` or `rtl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

fn default_skin() -> String {
    "classic".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudySessionKind {
    Quiz,
    Flashcards,
    LabFix,
    TrapCheck,
    CastRecap,
}

impl StudySessionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Quiz => "quiz",
            Self::Flashcards => "flashcards",
            Self::LabFix => "lab_fix",
            Self::TrapCheck => "trap_check",
            Self::CastRecap => "cast_recap",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "quiz" | "exam" => Some(Self::Quiz),
            "flashcards" | "flashcard" | "review" => Some(Self::Flashcards),
            "lab_fix" | "lab" => Some(Self::LabFix),
            "trap_check" | "trap" => Some(Self::TrapCheck),
            "cast_recap" | "cast" => Some(Self::CastRecap),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudySessionRecord {
    pub id: String,
    pub kind: StudySessionKind,
    pub explainer_id: Option<String>,
    pub subject_id: Option<String>,
    pub subject_name: Option<String>,
    pub title: String,
    pub cards_reviewed: i64,
    pub quizzes_passed: i64,
    pub misconceptions_cleared: i64,
    pub score: Option<f64>,
    pub duration_secs: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyWindowStats {
    pub sessions_completed: i64,
    pub active_days: i64,
    pub cards_reviewed: i64,
    pub quizzes_passed: i64,
    pub misconceptions_cleared: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyDayPulse {
    pub date: String,
    pub sessions_completed: i64,
    pub cards_reviewed: i64,
    pub quizzes_passed: i64,
    pub misconceptions_cleared: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectMasterySummary {
    pub subject_id: String,
    pub subject_name: String,
    pub subject_color: String,
    pub lesson_count: i64,
    pub average_mastery: f64,
    pub sessions_completed: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairedMisconceptionSummary {
    pub id: String,
    pub explainer_id: String,
    pub explainer_title: String,
    pub subject_name: Option<String>,
    pub concept: String,
    pub correction: String,
    pub resolved_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyDigest {
    pub generated_at: i64,
    pub week: StudyWindowStats,
    pub month: StudyWindowStats,
    pub days: Vec<StudyDayPulse>,
    pub subjects: Vec<SubjectMasterySummary>,
    pub repaired_misconceptions: Vec<RepairedMisconceptionSummary>,
    pub recent_sessions: Vec<StudySessionRecord>,
}
