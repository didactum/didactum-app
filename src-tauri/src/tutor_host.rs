use std::sync::Arc;

use db::{
    looks_like_prompt_echo, match_key, CreateExplainerInput, DidactumDb, NewFlashcard,
    OrganizeExplainerInput, Syllabus,
};
use protocol::{
    ApiError, ExplainerKind, LearnerProfile, LinkRelation, SearchHit, SearchQuery, Subject,
};
use protocol::locale::resolve_locale;
use serde_json::Value;
use tutor::{
    compile_flashcards_html, compile_quiz_html, sanitize_explainer_html, BoxFuture,
    CreateExplainerRequest, CreateFlashcardsRequest, CreateQuizRequest, ExplainerReadResult,
    ExplainerWriteResult, FlashcardsWriteResult, LibraryOutline, LinkConceptsRequest,
    LinkConceptsResult, LogMasteryRequest, LogMasteryResult, OrganizeLibraryRequest,
    InferenceSample, OrganizeLibraryResult, PatchExplainerRequest, SanitizerTally,
    SaveLearnerProfileRequest,
    SyllabusOutline, SyllabusOutlineSubject, TurnFault, TutorError, TutorHost,
};

use crate::profiles::ActiveProfile;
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
        // Always one of the twelve supported tags; names and regional tags map onto them.
        language: resolve_locale(&profile.language).code.to_string(),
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

/// Where a lesson may be filed, after snapping to the active syllabus' spelling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CanonicalCategory {
    pub subject: Option<String>,
    pub topic: Option<String>,
}

const CATEGORY_RULE: &str = "Category must come from the active syllabus, not the user's prompt.";

/// Library subjects the learner made that are real names (not echoes, not syllabus subjects).
fn custom_subjects<'a>(syllabus: Option<&Syllabus>, library: &'a [Subject]) -> Vec<&'a str> {
    library
        .iter()
        .map(|s| s.name.as_str())
        .filter(|name| !looks_like_prompt_echo(name))
        .filter(|name| syllabus.is_none_or(|syl| syl.find_subject(name).is_none()))
        .collect()
}

fn subject_choices(syllabus: Option<&Syllabus>, library: &[Subject]) -> String {
    let mut names: Vec<&str> = syllabus.map(Syllabus::subject_names).unwrap_or_default();
    names.extend(custom_subjects(syllabus, library).into_iter().take(20));
    format!("[{}]", names.join(", "))
}

/// Snaps a tool's `subject`/`topic` to the active syllabus, or refuses it with the fix.
///
/// 1. A syllabus subject or unit named exactly, in any case, or by an alias (`"AP Bio"`,
///    `"الفيزياء"`) becomes its canonical spelling; a unit given as the subject files under its
///    subject.
/// 2. A subject the learner already has in the library is accepted.
/// 3. Anything that reads like the learner's request (a question, a sentence, "help with", "my
///    ...") is refused, and so is a new subject outside an active syllabus. The error lists the
///    valid subjects so the tutor repairs the call on its next turn.
pub fn resolve_canonical_category(
    raw_subject: Option<&str>,
    raw_topic: Option<&str>,
    syllabus: Option<&Syllabus>,
    library: &[Subject],
) -> Result<CanonicalCategory, String> {
    let subject_in = raw_subject.map(str::trim).filter(|s| !s.is_empty());
    let topic_in = raw_topic.map(str::trim).filter(|s| !s.is_empty());
    let echo_error = || format!("{CATEGORY_RULE} Choose one of: {}", subject_choices(syllabus, library));

    let Some(syllabus) = syllabus else {
        // No active syllabus: any real name goes, a pasted request does not.
        if subject_in.into_iter().chain(topic_in).any(looks_like_prompt_echo) {
            return Err(echo_error());
        }
        return Ok(CanonicalCategory {
            subject: subject_in.map(str::to_string),
            topic: topic_in.map(str::to_string),
        });
    };

    let unit_of = |subject: &db::SyllabusSubject, raw: &str| -> Result<String, String> {
        if let Some(topic) = syllabus.find_topic(subject, raw) {
            return Ok(topic.name.clone());
        }
        if looks_like_prompt_echo(raw) {
            let units: Vec<&str> = subject.topics.iter().map(|t| t.name.as_str()).collect();
            return Err(format!(
                "{CATEGORY_RULE} The topic must be a {} unit, not the request. Choose one of: [{}]",
                subject.name,
                units.join(", ")
            ));
        }
        // A finer unit the syllabus does not list is fine under a syllabus subject.
        Ok(raw.to_string())
    };

    let Some(raw) = subject_in else {
        let Some(topic) = topic_in else {
            return Ok(CanonicalCategory::default());
        };
        if let Some((subject, unit)) = syllabus.find_topic_anywhere(topic) {
            return Ok(CanonicalCategory { subject: Some(subject.name.clone()), topic: Some(unit.name.clone()) });
        }
        if looks_like_prompt_echo(topic) {
            return Err(echo_error());
        }
        return Ok(CanonicalCategory { subject: None, topic: Some(topic.to_string()) });
    };

    if let Some(subject) = syllabus.find_subject(raw) {
        let topic = topic_in.map(|t| unit_of(subject, t)).transpose()?;
        return Ok(CanonicalCategory { subject: Some(subject.name.clone()), topic });
    }
    if let Some((subject, unit)) = syllabus.find_topic_anywhere(raw) {
        let topic = match topic_in {
            Some(t) => unit_of(subject, t)?,
            None => unit.name.clone(),
        };
        return Ok(CanonicalCategory { subject: Some(subject.name.clone()), topic: Some(topic) });
    }
    if looks_like_prompt_echo(raw) {
        return Err(echo_error());
    }
    let key = match_key(raw);
    if let Some(own) = custom_subjects(Some(syllabus), library).into_iter().find(|n| match_key(n) == key) {
        if topic_in.is_some_and(looks_like_prompt_echo) {
            return Err(format!("{CATEGORY_RULE} The topic must name a unit of {own}, not the request."));
        }
        return Ok(CanonicalCategory { subject: Some(own.to_string()), topic: topic_in.map(str::to_string) });
    }
    Err(format!(
        "{CATEGORY_RULE} '{raw}' is not a subject of the \"{}\" syllabus. Choose one of: {}, and put finer detail in `topic` or `tags`.",
        syllabus.name,
        subject_choices(Some(syllabus), library)
    ))
}

fn syllabus_outline(syllabus: &Syllabus) -> SyllabusOutline {
    SyllabusOutline {
        name: syllabus.name.clone(),
        subjects: syllabus
            .subjects
            .iter()
            .map(|s| SyllabusOutlineSubject {
                name: s.name.clone(),
                topics: s.topics.iter().map(|t| t.name.clone()).collect(),
            })
            .collect(),
    }
}

/// Concrete [`TutorHost`] backed by [`AppState`] (`DidactumDb`, `BlobStore`, `ShowingRegistry`).
///
/// It keeps the learner who was active when it was made, so a turn never writes into a
/// learner who was switched to while it ran.
pub struct AppTutorHost {
    state: Arc<AppState>,
    profile: ActiveProfile,
    /// The model and Deep Reasoning switch this turn runs with, for diagnostics.
    model: String,
    thinking: bool,
}

impl AppTutorHost {
    pub fn new(state: Arc<AppState>) -> Self {
        let profile = state.profiles.active();
        Self::for_profile(state, profile)
    }

    pub fn for_profile(state: Arc<AppState>, profile: ActiveProfile) -> Self {
        Self {
            state,
            profile,
            model: String::new(),
            thinking: false,
        }
    }

    pub fn for_model(mut self, model: impl Into<String>, thinking: bool) -> Self {
        self.model = model.into();
        self.thinking = thinking;
        self
    }

    /// The canonical (subject, topic) for a write tool, or the self-repair error.
    fn canonical_category(
        &self,
        subject: Option<String>,
        topic: Option<String>,
    ) -> Result<(Option<String>, Option<String>), TutorError> {
        if subject.is_none() && topic.is_none() {
            return Ok((None, None));
        }
        let host = |e: db::DbError| TutorError::Host(e.to_string());
        let syllabus = self.profile.db.active_syllabus().map_err(host)?;
        let library = self.profile.db.list_subjects_tree().map_err(host)?;
        let category =
            resolve_canonical_category(subject.as_deref(), topic.as_deref(), syllabus.as_ref(), &library)
                .map_err(TutorError::Rejected)?;
        Ok((category.subject, category.topic))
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

    fn record_sanitizer(&self, tally: SanitizerTally) {
        self.state.telemetry.record_explainer(
            tally.kind,
            None,
            None,
            None,
            Some((tally.stripped, tally.rejected)),
        );
    }

    fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
        Box::pin(async move {
            let subjects = self
                .profile
                .db
                .list_subjects_tree()
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let recent_explainers = self
                .profile
                .db
                .list_explainers(&SearchQuery {
                    limit: Some(25),
                    ..Default::default()
                })
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let stats = self.profile.db.get_study_stats().ok();
            let syllabus = match self.profile.db.active_syllabus() {
                Ok(active) => active.as_ref().map(syllabus_outline),
                Err(err) => {
                    tracing::warn!(error = %err, "could not read the active syllabus");
                    None
                }
            };
            Ok(LibraryOutline {
                subjects,
                recent_explainers,
                stats,
                syllabus,
            })
        })
    }

    fn create_explainer(
        &self,
        req: CreateExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        Box::pin(async move {
            // `parse_create_explainer_args` already sanitized `req.html`.
            let (subject, topic) = self.canonical_category(req.subject_name, req.topic_name)?;
            let html = req.html;
            let detail = self
                .profile
                .db
                .create_explainer(CreateExplainerInput {
                    title: req.title,
                    slug: Some(req.slug),
                    kind: req.kind,
                    difficulty: req.difficulty,
                    summary: req.summary,
                    subject,
                    topic,
                    tags: req.tags,
                    pinned: false,
                    html_body: html.clone(),
                    version_note: Some(req.version_note),
                    state: None,
                    store: None,
                })
                .map_err(|e| TutorError::Host(e.to_string()))?;

            if let Err(err) = self.profile.blobs.write_explainer_files(
                &detail.summary.id,
                detail.summary.current_version,
                &[("index.html".to_string(), html.into_bytes())],
            ) {
                let _ = self.profile.db.delete_explainer(&detail.summary.id);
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
                self.profile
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
                .profile
                .db
                .record_explainer_version(
                    &req.explainer_id,
                    &req.html,
                    &req.version_note,
                    req.title.as_deref(),
                    req.summary.as_deref(),
                )
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.profile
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
            let (subject, topic) = self.canonical_category(req.subject_name, req.topic_name)?;
            // The parser ships sanitized HTML; only a host-side compile fallback needs a pass.
            let html = if req.html.trim().is_empty() {
                sanitize_explainer_html(&compile_quiz_html(
                    &req.title,
                    &req.summary,
                    req.difficulty,
                    &req.questions,
                    self.state.showings.locale(),
                ))
                .html
            } else {
                req.html
            };

            let detail = self
                .profile
                .db
                .create_explainer(CreateExplainerInput {
                    title: req.title,
                    slug: Some(req.slug),
                    kind: ExplainerKind::Quiz,
                    difficulty: req.difficulty,
                    summary: req.summary,
                    subject,
                    topic,
                    tags: req.tags,
                    pinned: false,
                    html_body: html.clone(),
                    version_note: Some("Interactive mastery quiz".to_string()),
                    state: None,
                    store: None,
                })
                .map_err(|e| TutorError::Host(e.to_string()))?;

            if let Err(err) = self.profile.blobs.write_explainer_files(
                &detail.summary.id,
                detail.summary.current_version,
                &[("index.html".to_string(), html.into_bytes())],
            ) {
                let _ = self.profile.db.delete_explainer(&detail.summary.id);
                return Err(TutorError::Host(format!(
                    "failed to persist quiz HTML: {err}"
                )));
            }

            if let Some(parent_id) = req.source_explainer_id.as_deref() {
                if let Err(err) = self.profile.db.link_explainers(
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
                        .profile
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
                    let (subject, topic) =
                        self.canonical_category(req.subject_name, req.topic_name)?;
                    let title = req
                        .title
                        .clone()
                        .unwrap_or_else(|| "Flashcards Study Deck".to_string());
                    let html = req.deck_html.unwrap_or_else(|| {
                        sanitize_explainer_html(&compile_flashcards_html(
                            &title,
                            &req.cards,
                            self.state.showings.locale(),
                        ))
                        .html
                    });

                    let detail = self
                        .profile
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
                            subject,
                            topic,
                            tags: req.tags,
                            pinned: false,
                            html_body: html.clone(),
                            version_note: Some("Flashcard study deck".to_string()),
                            state: None,
                            store: None,
                        })
                        .map_err(|e| TutorError::Host(e.to_string()))?;

                    if let Err(err) = self.profile.blobs.write_explainer_files(
                        &detail.summary.id,
                        detail.summary.current_version,
                        &[("index.html".to_string(), html.into_bytes())],
                    ) {
                        let _ = self.profile.db.delete_explainer(&detail.summary.id);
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
                .profile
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
            let (subject, topic) = self.canonical_category(req.subject_name, req.topic_name)?;
            if let Some(ref sub) = subject {
                if req.subject_color.is_some() || req.subject_icon.is_some() {
                    self.profile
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
                .profile
                .db
                .organize_explainer(
                    &req.explainer_id,
                    OrganizeExplainerInput {
                        subject: subject.map(Some),
                        topic: topic.map(Some),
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
                .profile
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
            self.profile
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
                .profile
                .db
                .get_explainer(&id_owned)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            let blob = self
                .profile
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
                .profile
                .db
                .log_mastery(&req.explainer_id, req.mastery_score)
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let detail = self
                .profile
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
        Box::pin(async move { Ok(Some(load_learner_profile(&self.profile.db))) })
    }

    fn save_learner_profile(
        &self,
        req: SaveLearnerProfileRequest,
    ) -> BoxFuture<'_, Result<LearnerProfile, String>> {
        Box::pin(async move {
            let base = load_learner_profile(&self.profile.db);
            let saved = store_learner_profile(&self.profile.db, req.apply_to(base))
                .map_err(|e| e.to_string())?;
            self.state.set_learner_language(&saved.language);
            Ok(saved)
        })
    }

    fn skill_registry(&self) -> tutor::SkillRegistry {
        let hot_dir = self.state.hot_updates.active_skills_dir();
        let kiosk_active = self.state.kiosk.is_active();
        tutor::SkillRegistry::load_layered(hot_dir.as_deref(), true, kiosk_active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard() -> Syllabus {
        Syllabus {
            id: "std".into(),
            name: db::STANDARD_SYLLABUS_NAME.into(),
            is_active: true,
            is_builtin: true,
            created_at: 0,
            subjects: db::standard_syllabus(),
        }
    }

    fn library(names: &[&str]) -> Vec<Subject> {
        names
            .iter()
            .map(|name| Subject {
                id: name.to_string(),
                slug: name.to_lowercase(),
                name: name.to_string(),
                color: "#F7D16C".into(),
                icon: "book".into(),
                sort_order: 0,
                explainer_count: 1,
                topics: Vec::new(),
            })
            .collect()
    }

    fn resolve(subject: Option<&str>, topic: Option<&str>, lib: &[Subject]) -> Result<(Option<String>, Option<String>), String> {
        resolve_canonical_category(subject, topic, Some(&standard()), lib).map(|c| (c.subject, c.topic))
    }

    fn filed(subject: &str, topic: Option<&str>) -> Result<(Option<String>, Option<String>), String> {
        Ok((Some(subject.to_string()), topic.map(str::to_string)))
    }

    #[test]
    fn aliases_and_other_languages_snap_to_the_canonical_spelling() {
        assert_eq!(resolve(Some("AP Bio"), Some("mitosis"), &[]), filed("Biology", Some("Cell Biology")));
        assert_eq!(resolve(Some("الفيزياء"), Some("light"), &[]), filed("Physics", Some("Optics & Waves")));
        assert_eq!(resolve(Some("physics"), Some("optics and waves"), &[]), filed("Physics", Some("Optics & Waves")));
        assert_eq!(resolve(Some("Algebra"), None, &[]), filed("Mathematics", Some("Algebra")), "a unit given as the subject");
        assert_eq!(resolve(None, Some("Calculus"), &[]), filed("Mathematics", Some("Calculus")));
        assert_eq!(resolve(Some("Biology"), Some("Lab safety"), &[]), filed("Biology", Some("Lab safety")), "finer units are fine");
        assert_eq!(resolve(None, None, &[]), Ok((None, None)));
    }

    #[test]
    fn prompt_echoes_are_refused_with_the_valid_subjects_to_choose_from() {
        for (subject, topic) in [
            (Some("Explain why the sky is blue?"), None),
            (Some("Help me with my algebra homework"), None),
            (Some("Physics"), Some("Why is the sky blue")),
            (None, Some("help with my essay")),
        ] {
            let err = resolve(subject, topic, &[]).expect_err("an echo must not be filed");
            assert!(err.starts_with("Category must come from the active syllabus, not the user's prompt."), "{err}");
            assert!(err.contains("Choose one of: ["), "{err}");
        }
        let err = resolve(Some("Explain why the sky is blue?"), None, &[]).unwrap_err();
        assert!(err.contains("[Mathematics, Physics, Chemistry, Biology,"), "{err}");
        let err = resolve(Some("Physics"), Some("Why is the sky blue"), &[]).unwrap_err();
        assert!(err.contains("Optics & Waves"), "a topic error lists the subject's units: {err}");
    }

    #[test]
    fn the_learners_own_subjects_pass_and_invented_ones_do_not() {
        let lib = library(&["Cooking", "Why is the sky blue"]);
        assert_eq!(resolve(Some("cooking"), Some("Knife skills"), &lib), filed("Cooking", Some("Knife skills")));
        let err = resolve(Some("Quantum Basketweaving"), None, &lib).unwrap_err();
        assert!(err.contains("'Quantum Basketweaving' is not a subject"), "{err}");
        assert!(err.contains("Health & Medicine, Cooking]"), "custom subjects are offered too: {err}");
        assert!(!err.contains("Why is the sky blue"), "an old echo folder is never offered: {err}");
        assert!(resolve(Some("Why is the sky blue"), None, &lib).is_err(), "an existing echo folder is still refused");
    }

    #[test]
    fn with_the_syllabus_switched_off_only_echoes_are_refused() {
        let off = |s: &str| resolve_canonical_category(Some(s), None, None, &[]);
        assert_eq!(off("Quantum Basketweaving").unwrap().subject.as_deref(), Some("Quantum Basketweaving"));
        assert!(off("how to bake bread").is_err());
    }
}
