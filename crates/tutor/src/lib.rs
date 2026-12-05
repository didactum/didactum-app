pub mod client;
pub mod engine;
pub mod error;
pub mod media;
pub mod prompt;
pub mod sanitizer;
pub mod tools;

pub use client::{
    canonicalize_json, to_canonical_json_string, AssistantToolCall, CancelToken,
    ChatCompletionMessage, CompletionResponse, ContentPart, FunctionCall, ImageUrlPart,
    InklingClient, InklingClientConfig, MessageContent, StreamDelta, ToolDefinition,
    ToolFunctionDef,
};
pub use engine::{TurnOutput, TurnRequest, TutorEngine};
pub use error::TutorError;
pub use media::{
    extract_pdf, normalize_image_to_jpeg, process_attachment, AttachmentKind, PdfExtraction,
    ProcessedAttachment,
};
pub use prompt::{build_system_prompt, build_system_prompt_with_profile, DIDACTUM_STATIC_SYSTEM_PROMPT};
pub use sanitizer::{
    normalize_and_validate_study_kit, sanitize_explainer_html, SanitizeReport, StudyKitValidation,
};
pub use tools::{
    compile_flashcards_html, compile_quiz_html, tutor_tool_definitions, BoxFuture,
    CreateExplainerRequest, CreateFlashcardsRequest, CreateQuizRequest, ExplainerReadResult,
    ExplainerWriteResult, FlashcardInput, FlashcardsWriteResult, LibraryOutline,
    LinkConceptsRequest, LinkConceptsResult, LogMasteryRequest, LogMasteryResult,
    OrganizeLibraryRequest, OrganizeLibraryResult, PatchExplainerRequest, QuizQuestionInput,
    SaveLearnerProfileRequest, TutorHost,
};
