#![recursion_limit = "256"]

pub mod answer_guard;
pub mod arc;
pub mod build;
pub mod capabilities;
pub mod client;
pub mod docx;
pub mod engine;
pub mod error;
pub mod make;
pub mod media;
pub mod pptx;
pub mod prompt;
pub mod reply_json;
pub mod sanitizer;
pub mod sketch;
pub mod skills;
pub mod steward;
pub mod tools;
pub mod zip;

pub use answer_guard::{
    is_explicit_solution_request, AnswerGuardContext, AnswerSource, AnswerTarget,
    ExplainerKeyContext, GuardCheckResult,
};
pub use arc::{Arc, ArcStep};
pub use build::{
    builder_system_text, builder_tool_definitions, pin_args, related_in_library, run_external_builder_agent,
    BuildControl, BuildError, BuildInput, BuildOutcome, LessonBuilderAgent, SaveGate,
    MAX_BUILDER_TURNS, STEER_PREFIX,
};
pub use capabilities::{RecentFormat, Richness, MAX_RECENT_FORMATS};
pub use make::{compile_page, execute_make, execute_plan, page_prompt, CompiledPage, ToolOutcome, TurnMade};
pub use client::{
    canonicalize_json, canonicalize_schema_preserving_properties, http_status_of,
    to_canonical_json_string, AssistantToolCall, CancelToken, ChatCompletionMessage,
    CompletionResponse, ContentPart, FunctionCall, ImageUrlPart, InklingClient,
    InklingClientConfig, MessageContent, PromptTokensDetails, StreamDelta, StreamTimeouts,
    StreamTiming, StreamUsage, ToolDefinition, ToolFunctionDef, AGENT_MIN_MAX_TOKENS,
    PRIORITY_HEADER,
};
pub use engine::{
    clear_text_only_endpoints, extract_external_images, is_image_rejection_http_400,
    is_known_text_only_endpoint, mark_text_only_endpoint, run_external_turn,
    run_external_turn_multimodal, run_external_turn_with_callbacks, run_external_turn_with_system,
    strip_protocol_artifacts, verify_stage_truth, ExternalDelta,
    ExternalImage, ExternalTurnResult, EndpointRecovery, RecoveryCause, TurnOutput, TurnRequest,
    TutorEngine,
};
pub use error::TutorError;
pub use reply_json::{extract_json_object, strip_code_fence, strip_think_blocks};
pub use docx::{extract_docx_text, MAX_DOCX_INFLATED_BYTES};
pub use pptx::{
    extract_pptx_deck, extract_pptx_title_from_slide_xml, format_pptx_text, format_slide_page,
    PptxDeck, PptxSlide, MAX_PPTX_INFLATED_BYTES, SPEAKER_NOTES_MARKER,
};
pub use media::{
    classify_attachment, data_uri, pdf_page_slots, sniff_file_kind, extract_pdf, frame_luma_grid, is_docx, is_pptx, normalize_image_to_jpeg, ocr_image_lines,
    ocr_image_text, process_attachment, process_attachment_pages, render_pdf_page, warm_up_ocr, PDF_EXTRACTIONS, speak, speech_recognition_available, stop_speaking, dictation_poll, dictation_start, dictation_stop, DictationSnapshot, transcribe_pcm,
    voice_count, AttachmentKind, OcrLineBox, PdfExtraction, PdfPage, ProcessedAttachment,
    DOCX_MIME, PPTX_MIME,
};
pub use prompt::{
    build_system_prompt, build_system_prompt_for_turn, build_system_prompt_for_turn_with_registry,
    build_system_prompt_with_profile, build_tier2_context_tail, clean_custom_instructions,
    custom_instructions_block, ChatStyle, DIDACTUM_STATIC_SYSTEM_PROMPT, MAX_CUSTOM_INSTRUCTIONS_CHARS,
};
pub use sanitizer::{
    normalize_and_validate_study_kit, replace_slide, sanitize_explainer_html, sanitize_fragment,
    CleanFragment, SanitizeReport, StudyKitValidation, DECK_THEMES, SLIDE_LAYOUTS,
};
pub use skills::{
    all_skills, find_skill, match_skills, parse_skill_markdown, AgentSkill, SkillRegistry,
    SkillSpec, BUILTIN_SKILLS, MAX_HOT_SKILLS, MAX_HOT_SKILL_FILE_BYTES,
    MAX_HOT_SKILL_INSTRUCTIONS_CHARS,
};
pub use tools::{
    ActiveMisconception, CheatItem, CheatSection, MisconceptionNote, NotebookCell, TestQuestion,
    compile_cheatsheet_html, compile_flashcards_html, compile_notebook_html, compile_quiz_html,
    compile_slideshow_html, compile_test_html, execute_load_skill,
    execute_load_skill_with_registry,
    parse_create_slideshow_args, parse_show_args, resolve_slide_patch, slide_patch_target, tutor_tool_definitions,
    BoxFuture, BuildNote, BuildPhase, BuildQueue, BuildReceipt, BuildRequest, CreateExplainerRequest, CreateFlashcardsRequest, CreateQuizRequest, ExplainerReadResult,
    ExplainerWriteResult, FlashcardInput, FlashcardsWriteResult, GuardBlockEvent, InferenceSample, LibraryOutline,
    LinkConceptsRequest, LinkConceptsResult, LogMasteryRequest, LogMasteryResult,
    OrganizeLibraryRequest, OrganizeLibraryResult, PatchExplainerRequest, QuizQuestionInput,
    RenderReceipt, SanitizerTally, SaveLearnerProfileRequest, SaveStageSessionRequest, ShowRequest, ShowResult,
    SlideInput, SlideshowBuild,
    SyllabusOutline, SyllabusOutlineSubject, TurnFault, TutorHost, WriteCheckVerdict, SLIDESHOW_TAG,
    foreground_tool_definitions, TOOL_CANCEL_BUILD, TOOL_LOAD_SKILL, TOOL_MAKE, TOOL_PLAN,
    TOOL_SHOW,
};
