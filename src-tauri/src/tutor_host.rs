use std::sync::Arc;

use db::{CreateExplainerInput, DidactumDb, NewFlashcard, OrganizeExplainerInput};
use protocol::{ApiError, ExplainerKind, LearnerProfile, LinkRelation, SearchHit, SearchQuery};
use serde_json::Value;
use tutor::{
    compile_flashcards_html, compile_quiz_html, sanitize_explainer_html, BoxFuture,
    CreateExplainerRequest, CreateFlashcardsRequest, CreateQuizRequest, ExplainerReadResult,
    ExplainerWriteResult, FlashcardsWriteResult, LibraryOutline, LinkConceptsRequest,
    LinkConceptsResult, LogMasteryRequest, LogMasteryResult, OrganizeLibraryRequest,
    InferenceSample, OrganizeLibraryResult, PatchExplainerRequest, SaveLearnerProfileRequest,
    TurnFault, TutorError, TutorHost,
};

use crate::state::{AppEvent, AppState};

/// SQLite `settings` key holding the learner's bracketed profile.
pub const SETTING_LEARNER_PROFILE: &str = "learner_profile";

/// Longest a single bracket may be. Brackets are spliced into every system prompt.
const BRACKET_MAX_CHARS: usize = 240;

/// The saved learner profile, or `LearnerProfile::default()` when none is stored (or the stored
/// value no longer parses: a corrupt row must never stop the tutor from answering).
pub fn load_learner_profile(db: &DidactumDb) -> LearnerProfile {
    db.get_setting(SETTING_LEARNER_PROFILE)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<LearnerProfile>(v).ok())
        .unwrap_or_default()
}

/// Collapse whitespace/newlines and cap each bracket; a blank bracket falls back to its default.
pub fn normalize_profile(profile: LearnerProfile) -> LearnerProfile {
    let defaults = LearnerProfile::default();
    let clean = |value: String, default: String| -> String {
        let one_line = value.split_whitespace().collect::<Vec<_>>().join(" ");
        let capped: String = one_line.chars().take(BRACKET_MAX_CHARS).collect();
        if capped.is_empty() {
            default
        } else {
            capped
        }
    };
    LearnerProfile {
        configured: profile.configured,
        who: clean(profile.who, defaults.who),
        location: clean(profile.location, defaults.location),
        use_case: clean(profile.use_case, defaults.use_case),
        level: clean(profile.level, defaults.level),
        answer_length: clean(profile.answer_length, defaults.answer_length),
        sources: clean(profile.sources, defaults.sources),
        hates: clean(profile.hates, defaults.hates),
        risk: clean(profile.risk, defaults.risk),
        language: clean(profile.language, defaults.language),
    }
}

/// Normalize and persist the profile; returns what was stored.
pub fn store_learner_profile(
    db: &DidactumDb,
    profile: LearnerProfile,
) -> Result<LearnerProfile, ApiError> {
    let profile = normalize_profile(profile);
    let value: Value = serde_json::to_value(&profile)
        .map_err(|e| ApiError::internal(format!("failed to encode learner profile: {e}")))?;
    db.set_setting(SETTING_LEARNER_PROFILE, &value)?;
    Ok(profile)
}

/// Concrete [`TutorHost`] backed by [`AppState`] (`DidactumDb`, `BlobStore`, `ShowingRegistry`).
pub struct AppTutorHost {
    state: Arc<AppState>,
    /// The model and Deep Reasoning switch this turn runs with, for diagnostics.
    model: String,
    thinking: bool,
}

impl AppTutorHost {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            state,
            model: String::new(),
            thinking: false,
        }
    }

    pub fn for_model(mut self, model: impl Into<String>, thinking: bool) -> Self {
        self.model = model.into();
        self.thinking = thinking;
        self
    }
}

impl TutorHost for AppTutorHost {
    fn record_inference(&self, sample: InferenceSample) {
        self.state
            .telemetry
            .record_inference(&self.model, self.thinking, &sample);
    }

    fn record_turn_fault(&self, fault: TurnFault, turn_index: usize) {
        self.state.telemetry.record_turn_fault(fault, turn_index);
    }

    fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
        Box::pin(async move {
            let subjects = self
                .state
                .db
                .list_subjects_tree()
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let recent_explainers = self
                .state
                .db
                .list_explainers(&SearchQuery {
                    limit: Some(25),
                    ..Default::default()
                })
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let stats = self.state.db.get_study_stats().ok();
            Ok(LibraryOutline {
                subjects,
                recent_explainers,
                stats,
            })
        })
    }

    fn create_explainer(
        &self,
        req: CreateExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        Box::pin(async move {
            // `parse_create_explainer_args` already sanitized `req.html`.
            let html = req.html;
            let detail = self
                .state
                .db
                .create_explainer(CreateExplainerInput {
                    title: req.title,
                    slug: Some(req.slug),
                    kind: req.kind,
                    difficulty: req.difficulty,
                    summary: req.summary,
                    subject: req.subject_name,
                    topic: req.topic_name,
                    tags: req.tags,
                    pinned: false,
                    html_body: html.clone(),
                    version_note: Some(req.version_note),
                    state: None,
                    store: None,
                })
                .map_err(|e| TutorError::Host(e.to_string()))?;

            if let Err(err) = self.state.blobs.write_explainer_files(
                &detail.summary.id,
                detail.summary.current_version,
                &[("index.html".to_string(), html.into_bytes())],
            ) {
                let _ = self.state.db.delete_explainer(&detail.summary.id);
                return Err(TutorError::Host(format!(
                    "failed to persist explainer HTML: {err}"
                )));
            }

            self.state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug.clone()),
                Some(detail.summary.current_version),
            ));

            Ok(ExplainerWriteResult {
                explainer_id: detail.summary.id,
                slug: detail.summary.slug,
                title: detail.summary.title,
                version: detail.summary.current_version,
                subject_name: detail.summary.subject_name,
                topic_name: detail.summary.topic_name,
            })
        })
    }

    fn patch_explainer(
        &self,
        req: PatchExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        Box::pin(async move {
            // `parse_patch_explainer_args` already sanitized `req.html`.
            if req.difficulty.is_some() || req.tags.is_some() {
                self.state
                    .db
                    .organize_explainer(
                        &req.explainer_id,
                        OrganizeExplainerInput {
                            difficulty: req.difficulty,
                            tags: req.tags,
                            ..Default::default()
                        },
                    )
                    .map_err(|e| TutorError::Host(e.to_string()))?;
            }

            let detail = self
                .state
                .db
                .record_explainer_version(
                    &req.explainer_id,
                    &req.html,
                    &req.version_note,
                    req.title.as_deref(),
                    req.summary.as_deref(),
                )
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.state
                .blobs
                .write_explainer_files(
                    &detail.summary.id,
                    detail.summary.current_version,
                    &[("index.html".to_string(), req.html.into_bytes())],
                )
                .map_err(|e| TutorError::Host(format!("failed to persist patched HTML: {e}")))?;

            self.state.refresh_showings_for_explainer(&detail);
            self.state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug.clone()),
                Some(detail.summary.current_version),
            ));

            Ok(ExplainerWriteResult {
                explainer_id: detail.summary.id,
                slug: detail.summary.slug,
                title: detail.summary.title,
                version: detail.summary.current_version,
                subject_name: detail.summary.subject_name,
                topic_name: detail.summary.topic_name,
            })
        })
    }

    fn create_quiz(
        &self,
        req: CreateQuizRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        Box::pin(async move {
            // The parser ships sanitized HTML; only a host-side compile fallback needs a pass.
            let html = if req.html.trim().is_empty() {
                sanitize_explainer_html(&compile_quiz_html(
                    &req.title,
                    &req.summary,
                    req.difficulty,
                    &req.questions,
                ))
                .html
            } else {
                req.html
            };

            let detail = self
                .state
                .db
                .create_explainer(CreateExplainerInput {
                    title: req.title,
                    slug: Some(req.slug),
                    kind: ExplainerKind::Quiz,
                    difficulty: req.difficulty,
                    summary: req.summary,
                    subject: req.subject_name,
                    topic: req.topic_name,
                    tags: req.tags,
                    pinned: false,
                    html_body: html.clone(),
                    version_note: Some("Interactive mastery quiz".to_string()),
                    state: None,
                    store: None,
                })
                .map_err(|e| TutorError::Host(e.to_string()))?;

            if let Err(err) = self.state.blobs.write_explainer_files(
                &detail.summary.id,
                detail.summary.current_version,
                &[("index.html".to_string(), html.into_bytes())],
            ) {
                let _ = self.state.db.delete_explainer(&detail.summary.id);
                return Err(TutorError::Host(format!(
                    "failed to persist quiz HTML: {err}"
                )));
            }

            if let Some(parent_id) = req.source_explainer_id.as_deref() {
                if let Err(err) = self.state.db.link_explainers(
                    parent_id,
                    &detail.summary.id,
                    LinkRelation::Related,
                ) {
                    tracing::warn!(
                        parent = %parent_id,
                        quiz = %detail.summary.id,
                        error = %err,
                        "could not link quiz to parent explainer"
                    );
                }
            }

            self.state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug.clone()),
                Some(detail.summary.current_version),
            ));

            Ok(ExplainerWriteResult {
                explainer_id: detail.summary.id,
                slug: detail.summary.slug,
                title: detail.summary.title,
                version: detail.summary.current_version,
                subject_name: detail.summary.subject_name,
                topic_name: detail.summary.topic_name,
            })
        })
    }

    fn create_flashcards(
        &self,
        req: CreateFlashcardsRequest,
    ) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> {
        Box::pin(async move {
            let new_cards: Vec<NewFlashcard> = req
                .cards
                .iter()
                .map(|c| NewFlashcard {
                    front: c.front.clone(),
                    back: c.back.clone(),
                    hint: c.hint.clone(),
                })
                .collect();

            let (explainer_id, slug, version, deck_created) =
                if let Some(target_id) = req.explainer_id.as_deref() {
                    let detail = self
                        .state
                        .db
                        .get_explainer(target_id)
                        .map_err(|e| TutorError::Host(e.to_string()))?;
                    (
                        detail.summary.id,
                        Some(detail.summary.slug),
                        Some(detail.summary.current_version),
                        false,
                    )
                } else {
                    let title = req
                        .title
                        .clone()
                        .unwrap_or_else(|| "Flashcards Study Deck".to_string());
                    let html = req.deck_html.unwrap_or_else(|| {
                        sanitize_explainer_html(&compile_flashcards_html(&title, &req.cards)).html
                    });

                    let detail = self
                        .state
                        .db
                        .create_explainer(CreateExplainerInput {
                            title,
                            slug: req.slug,
                            kind: ExplainerKind::Flashcards,
                            difficulty: protocol::Difficulty::Intermediate,
                            summary: format!(
                                "Spaced-repetition deck with {} active-recall cards.",
                                req.cards.len()
                            ),
                            subject: req.subject_name,
                            topic: req.topic_name,
                            tags: req.tags,
                            pinned: false,
                            html_body: html.clone(),
                            version_note: Some("Flashcard study deck".to_string()),
                            state: None,
                            store: None,
                        })
                        .map_err(|e| TutorError::Host(e.to_string()))?;

                    if let Err(err) = self.state.blobs.write_explainer_files(
                        &detail.summary.id,
                        detail.summary.current_version,
                        &[("index.html".to_string(), html.into_bytes())],
                    ) {
                        let _ = self.state.db.delete_explainer(&detail.summary.id);
                        return Err(TutorError::Host(format!(
                            "failed to persist flashcard deck HTML: {err}"
                        )));
                    }

                    (
                        detail.summary.id,
                        Some(detail.summary.slug),
                        Some(detail.summary.current_version),
                        true,
                    )
                };

            let inserted = self
                .state
                .db
                .add_flashcards(&explainer_id, new_cards)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.state.emit(AppEvent::library_changed(
                Some(explainer_id.clone()),
                slug.clone(),
                version,
            ));

            Ok(FlashcardsWriteResult {
                explainer_id,
                slug,
                version,
                card_ids: inserted.into_iter().map(|c| c.id).collect(),
                deck_created,
            })
        })
    }

    fn organize_library(
        &self,
        req: OrganizeLibraryRequest,
    ) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> {
        Box::pin(async move {
            if let Some(ref sub) = req.subject_name {
                if req.subject_color.is_some() || req.subject_icon.is_some() {
                    self.state
                        .db
                        .upsert_subject(
                            sub,
                            req.subject_color.as_deref(),
                            req.subject_icon.as_deref(),
                            None,
                        )
                        .map_err(|e| TutorError::Host(e.to_string()))?;
                }
            }

            let detail = self
                .state
                .db
                .organize_explainer(
                    &req.explainer_id,
                    OrganizeExplainerInput {
                        subject: req.subject_name.map(Some),
                        topic: req.topic_name.map(Some),
                        tags: req.tags,
                        pinned: req.pinned,
                        ..Default::default()
                    },
                )
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug.clone()),
                Some(detail.summary.current_version),
            ));

            Ok(OrganizeLibraryResult {
                explainer_id: detail.summary.id,
                subject_id: detail.summary.subject_id,
                subject_name: detail.summary.subject_name,
                topic_id: detail.summary.topic_id,
                topic_name: detail.summary.topic_name,
                tags: detail.summary.tags,
                pinned: detail.summary.pinned,
            })
        })
    }

    fn link_concepts(
        &self,
        req: LinkConceptsRequest,
    ) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> {
        Box::pin(async move {
            let link = self
                .state
                .db
                .link_explainers(&req.source_id, &req.target_id, req.relation)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.state.emit(AppEvent::library_changed(
                Some(link.source_id.clone()),
                None,
                None,
            ));

            Ok(LinkConceptsResult {
                source_id: link.source_id,
                target_id: link.target_id,
                relation: link.relation,
            })
        })
    }

    fn search_library(&self, query: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> {
        Box::pin(async move {
            self.state
                .db
                .search(&query)
                .map_err(|e| TutorError::Host(e.to_string()))
        })
    }

    fn get_explainer(
        &self,
        explainer_id: &str,
    ) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> {
        let id_owned = explainer_id.to_string();
        Box::pin(async move {
            let detail = self
                .state
                .db
                .get_explainer(&id_owned)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            let blob = self
                .state
                .blobs
                .read_explainer_file(
                    &detail.summary.id,
                    detail.summary.current_version,
                    "index.html",
                )
                .map_err(|e| TutorError::Host(format!("failed to read explainer HTML: {e}")))?;

            let html = String::from_utf8_lossy(&blob.bytes).into_owned();
            Ok(ExplainerReadResult { detail, html })
        })
    }

    fn log_mastery(
        &self,
        req: LogMasteryRequest,
    ) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> {
        Box::pin(async move {
            let score = self
                .state
                .db
                .log_mastery(&req.explainer_id, req.mastery_score)
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let detail = self
                .state
                .db
                .get_explainer(&req.explainer_id)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug),
                Some(detail.summary.current_version),
            ));

            Ok(LogMasteryResult {
                explainer_id: detail.summary.id,
                mastery_score: score,
            })
        })
    }

    fn get_learner_profile(&self) -> BoxFuture<'_, Result<Option<LearnerProfile>, String>> {
        Box::pin(async move { Ok(Some(load_learner_profile(&self.state.db))) })
    }

    fn save_learner_profile(
        &self,
        req: SaveLearnerProfileRequest,
    ) -> BoxFuture<'_, Result<LearnerProfile, String>> {
        Box::pin(async move {
            let base = load_learner_profile(&self.state.db);
            let saved = store_learner_profile(&self.state.db, req.apply_to(base))
                .map_err(|e| e.to_string())?;
            Ok(saved)
        })
    }
}
