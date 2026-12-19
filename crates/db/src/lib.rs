pub mod chat;
pub mod cheatsheet;
pub mod checkpoint;
pub mod db;
pub mod error;
pub mod explainers;
pub mod export;
pub mod html_text;
pub mod misconceptions;
pub mod recall;
pub mod search;
pub mod sm2;
pub mod starters;
pub mod syllabus;
pub mod taxonomy;
pub mod telemetry;

pub use chat::{AppendMessageInput, SaveAttachmentInput};
pub use cheatsheet::{
    parse_cheatsheet_enrichment, CheatsheetCard, CheatsheetEnrichment, CheatsheetLessonSummary,
    CheatsheetMisconception, CheatsheetMnemonic, CheatsheetRequest, SynthesizedCheatsheet,
};
pub use checkpoint::{SessionCheckpoint, CHECKPOINT_KINDS, MAX_CHECKPOINT_BYTES};
pub use db::DidactumDb;
pub use error::DbError;
pub use explainers::{ConceptGraph, CreateExplainerInput, OrganizeExplainerInput};
pub use export::{export_standalone_html, ExportAppearance, ExportAssets};
pub use html_text::extract_plain_text;
pub use search::{build_fts_match, parse_search_query, MasteryBand, ParsedSearchQuery};
pub use syllabus::{
    CoverageSubject, CoverageUnit, SyllabusCoverage,
    looks_like_prompt_echo, match_key, parse_syllabus_outline, standard_syllabus, ReclassifiedExplainer,
    ReclassifyReport, Syllabus, SyllabusSubject, SyllabusSummary, SyllabusTopic, MAX_SYLLABUS_TEXT_BYTES,
    STANDARD_SYLLABUS_NAME,
};
pub use telemetry::{TelemetryRow, TELEMETRY_QUEUE_CAP};
pub use sm2::{compute_sm2, DueScope, FlashcardSnapshot, NewFlashcard, Sm2Step, EASE_FLOOR, MAX_INTERVAL_DAYS};
pub use starters::{FLAGSHIP_STARTER_SLUG, STARTER_REVISION_KEY, STARTER_SEEDED_KEY};
pub use recall::retrievability;
pub use misconceptions::{
    ExamAnswer, ExamMiss, ExamQuestion, ExamResult, Misconception, PracticeItem, StageCard,
    TopicReadiness, TrapOption, TrapQuestion, WeakPrerequisite,
};
