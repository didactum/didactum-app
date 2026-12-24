pub mod archive;
pub mod builds;
pub mod chat;
pub mod cheatsheet;
pub mod checkpoint;
pub mod db;
pub mod decks;
pub mod error;
pub mod explainers;
pub mod export;
pub mod html_text;
pub mod misconceptions;
pub mod recall;
pub mod search;
pub mod sm2;
pub mod spoilers;
pub mod starters;
pub mod syllabus;
pub mod taxonomy;
pub mod telemetry;
pub mod trail;

pub use archive::{Archive, ArchiveBlob, MergeReport, ARCHIVE_EXTENSION, ARCHIVE_FORMAT};
pub use builds::{BuildMade, BuildPatch, BuildRow, Enqueued, NewBuild, MAX_OPEN_BUILDS};
pub use chat::{AppendMessageInput, SaveAttachmentInput, SaveSourceWorkInput};
pub use cheatsheet::{
    parse_cheatsheet_enrichment, CheatsheetCard, CheatsheetEnrichment, CheatsheetLessonSummary,
    CheatsheetMisconception, CheatsheetMnemonic, CheatsheetRequest, SynthesizedCheatsheet,
};
pub use checkpoint::{SessionCheckpoint, CHECKPOINT_KINDS, MAX_CHECKPOINT_BYTES};
pub use db::DidactumDb;
pub use decks::{
    build_apkg_bytes, build_tsv_bytes, parse_apkg_deck, parse_delimited_deck, strip_anki_html,
    DeckExportFormat, DeckImportFormat, ExportedDeck, ParsedDeck, MAX_APKG_BYTES,
    MAX_APKG_INFLATED_BYTES, MAX_IMPORTED_CARDS,
};
pub use error::DbError;
pub use explainers::{
    ConceptGraph, CreateExplainerInput, OrganizeExplainerInput, PurgeReport, RETENTION_DAYS,
    RETENTION_SECS,
};
pub use export::{export_standalone_html, export_weekly_digest_html, ExportAppearance, ExportAssets};
pub use html_text::extract_plain_text;
pub use search::{build_fts_match, parse_search_query, MasteryBand, ParsedSearchQuery};
pub use syllabus::{
    format_target_date, looks_like_prompt_echo, match_key, parse_syllabus_outline,
    parse_target_date, standard_syllabus, CoverageSubject, CoverageUnit, ExamReadiness,
    ReclassifiedExplainer, ReclassifyReport, Syllabus, SyllabusCoverage, SyllabusSubject,
    SyllabusSummary, SyllabusTopic, MAX_SYLLABUS_TEXT_BYTES, STANDARD_SYLLABUS_NAME,
};
pub use telemetry::{DailyCounterRow, TelemetryRow, TELEMETRY_QUEUE_CAP};
pub use trail::{Draft, WriteIntent, WriteVerdict};
pub use sm2::{
    compute_sm2, DueScope, FlashcardSnapshot, NewFlashcard, PreExamSprintItem,
    RecordStudySessionInput, Sm2Step, EASE_FLOOR, MAX_INTERVAL_DAYS, SECONDS_PER_DAY,
};
pub use spoilers::{
    is_spoiler_key, is_unrevealed_spoiler_key, strip_flashcard_back,
    strip_misconception_correction, strip_spoilers_value, SPOILER_KEYS, UNREVEALED_SPOILER_KEYS,
};
pub use starters::{FLAGSHIP_STARTER_SLUG, STARTER_REVISION_KEY, STARTER_SEEDED_KEY};
pub use recall::retrievability;
pub use misconceptions::{
    ExamAnswer, ExamMiss, ExamQuestion, ExamResult, Misconception, PracticeItem, StageCard,
    TopicReadiness, TrapOption, TrapQuestion, WeakPrerequisite,
};
