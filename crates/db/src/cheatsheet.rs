//! Deterministic offline Cheatsheet synthesis and tutor-enriched version rendering.
//!
//! Combines studied topic/lesson summaries, due/lapsed/missed flashcards, recorded misconceptions,
//! completed Practice Exam misses, and saved self-check quiz questions into a single self-contained,
//! interactive, print-ready Study Kit HTML page without requiring an LLM.

use std::collections::HashSet;

use protocol::escape::escape_html;
use protocol::locale::Locale;
use protocol::quiz::{self, QuizQuestion};
use protocol::types::{Difficulty, ExplainerKind, SearchQuery};
use protocol::validation::slugify;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::{now_secs, resolve_explainer_id, resolve_subject_id, DidactumDb};
use crate::error::DbError;
use crate::explainers::CreateExplainerInput;
use crate::misconceptions::{ExamResult, Misconception};
use crate::recall::{live_mastery_sql, retrievability};
use crate::sm2::{DueScope, ScopeArgs, SCOPE_FILTER, SCOPE_JOINS, SECONDS_PER_DAY};

const MAX_SUMMARIES: usize = 12;
const MAX_CARDS: usize = 12;
const MAX_MISCONCEPTIONS: usize = 10;
const MAX_SELF_CHECKS: usize = 5;
const MISSED_WINDOW_DAYS: i64 = 30;
const RECALL_FADING_THRESHOLD: f64 = 0.7;

/// Input for [`DidactumDb::synthesize_cheatsheet`].
#[derive(Debug, Clone, Default)]
pub struct CheatsheetRequest {
    pub subject: Option<String>,
    pub topic: Option<String>,
    pub explainer_id: Option<String>,
    pub exam_result: Option<ExamResult>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheatsheetLessonSummary {
    pub explainer_id: String,
    pub title: String,
    pub topic_name: Option<String>,
    pub mastery_score: f64,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheatsheetCard {
    pub front: String,
    pub back: String,
    pub hint: Option<String>,
    pub due: bool,
    pub lapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheatsheetMisconception {
    pub concept: String,
    pub wrong_belief: String,
    pub correction: String,
    pub hits: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheatsheetMnemonic {
    pub concept: String,
    pub hook: String,
}

/// Optional structured enrichment returned by a local or CLI model.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheatsheetEnrichment {
    pub summary: Option<String>,
    pub synthesis: Vec<String>,
    pub mnemonics: Vec<CheatsheetMnemonic>,
    pub traps: Vec<CheatsheetMisconception>,
    pub cards: Vec<CheatsheetCard>,
    #[serde(skip)]
    pub questions: Vec<QuizQuestion>,
}

/// Deterministic cheatsheet synthesis output ready to persist via `CreateExplainerInput` or enrich.
#[derive(Debug, Clone)]
pub struct SynthesizedCheatsheet {
    pub title: String,
    pub slug: String,
    pub summary: String,
    pub subject: Option<String>,
    pub topic: Option<String>,
    pub tags: Vec<String>,
    pub html: String,
    pub source_explainer_ids: Vec<String>,
    pub lesson_summaries: Vec<CheatsheetLessonSummary>,
    pub cards: Vec<CheatsheetCard>,
    pub misconceptions: Vec<CheatsheetMisconception>,
    pub self_checks: Vec<QuizQuestion>,
    pub context_digest: String,
}

impl SynthesizedCheatsheet {
    pub fn into_create_input(self) -> CreateExplainerInput {
        CreateExplainerInput {
            title: self.title,
            slug: Some(self.slug),
            kind: ExplainerKind::Cheatsheet,
            difficulty: Difficulty::Intermediate,
            summary: self.summary,
            subject: self.subject,
            topic: self.topic,
            tags: self.tags,
            pinned: false,
            html_body: self.html,
            version_note: Some("Offline cheatsheet synthesis".to_string()),
            state: None,
            store: None,
        }
    }

    /// Merges online/local model enrichment onto the deterministic base without dropping
    /// recorded misconceptions or due/missed cards, and returns `(html, summary)`.
    pub fn render_enriched_html(
        &self,
        enrichment: &CheatsheetEnrichment,
        locale: Locale,
    ) -> (String, String) {
        let mut cards = self.cards.clone();
        let mut seen_fronts: HashSet<String> =
            cards.iter().map(|c| c.front.trim().to_ascii_lowercase()).collect();
        for card in &enrichment.cards {
            let key = card.front.trim().to_ascii_lowercase();
            if !key.is_empty() && !card.back.trim().is_empty() && seen_fronts.insert(key) {
                cards.push(card.clone());
                if cards.len() >= MAX_CARDS + 4 {
                    break;
                }
            }
        }

        let mut traps = self.misconceptions.clone();
        let mut seen_traps: HashSet<String> = traps
            .iter()
            .map(|m| format!("{}::{}", m.concept.to_ascii_lowercase(), m.wrong_belief.to_ascii_lowercase()))
            .collect();
        for trap in &enrichment.traps {
            let key = format!(
                "{}::{}",
                trap.concept.to_ascii_lowercase(),
                trap.wrong_belief.to_ascii_lowercase()
            );
            if !trap.concept.trim().is_empty()
                && !trap.wrong_belief.trim().is_empty()
                && !trap.correction.trim().is_empty()
                && seen_traps.insert(key)
            {
                traps.push(trap.clone());
                if traps.len() >= MAX_MISCONCEPTIONS + 2 {
                    break;
                }
            }
        }

        let mut questions = self.self_checks.clone();
        let mut seen_q: HashSet<String> =
            questions.iter().map(|q| q.q.trim().to_ascii_lowercase()).collect();
        for q in &enrichment.questions {
            let key = q.q.trim().to_ascii_lowercase();
            if !key.is_empty() && seen_q.insert(key) {
                questions.push(q.clone());
                if questions.len() >= MAX_SELF_CHECKS + 2 {
                    break;
                }
            }
        }

        let summary = enrichment
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.summary.clone());

        let html = render_cheatsheet_document(
            &self.title,
            self.subject.as_deref(),
            self.topic.as_deref(),
            &summary,
            &self.lesson_summaries,
            &enrichment.synthesis,
            &enrichment.mnemonics,
            &traps,
            &cards,
            &questions,
            locale,
        );
        (html, summary)
    }
}

struct LessonRow {
    id: String,
    title: String,
    version: i64,
    summary: String,
    body_text: String,
    topic_name: Option<String>,
    mastery_score: f64,
    missed_json: String,
}

struct CardRow {
    explainer_id: String,
    front: String,
    back: String,
    hint: Option<String>,
    interval_days: i64,
    lapses: i64,
    due_at: i64,
    last_reviewed_at: Option<i64>,
}

struct ScopeResolution {
    subject_id: Option<String>,
    subject_name: Option<String>,
    topic_id: Option<String>,
    topic_name: Option<String>,
    explainer_id: Option<String>,
    explainer_title: Option<String>,
}

impl DidactumDb {
    /// Deterministically distills studied lessons, due/missed flashcards, recorded misconceptions,
    /// completed exam misses, and saved self-checks into a one-page offline Study Kit cheatsheet.
    pub fn synthesize_cheatsheet(
        &self,
        req: &CheatsheetRequest,
        locale: Locale,
        mut read_html: impl FnMut(&str, i64) -> Option<String>,
    ) -> Result<SynthesizedCheatsheet, DbError> {
        let now = now_secs();
        let missed_since = now - MISSED_WINDOW_DAYS * SECONDS_PER_DAY;
        let has_exam_misses = req
            .exam_result
            .as_ref()
            .is_some_and(|e| !e.misses.is_empty() || !e.topics.is_empty());

        if clean_opt(req.subject.as_deref()).is_none()
            && clean_opt(req.topic.as_deref()).is_none()
            && clean_opt(req.explainer_id.as_deref()).is_none()
            && !has_exam_misses
        {
            return Err(DbError::InvalidInput(
                "cheatsheet requires a subject, topic, lesson, or completed exam".to_string(),
            ));
        }

        let resolved = self.read(|conn| resolve_cheatsheet_scope(conn, req))?;

        let due_scope = DueScope {
            explainer: resolved.explainer_id.as_deref(),
            subject: resolved.subject_id.as_deref(),
            topic: resolved.topic_id.as_deref(),
        };
        let ScopeArgs { explainer, subject, subject_slug, topic, topic_slug } =
            ScopeArgs::new(due_scope);

        let exam_explainer_ids: Vec<String> = req
            .exam_result
            .as_ref()
            .map(|exam| {
                let mut ids = Vec::new();
                for miss in &exam.misses {
                    if !ids.contains(&miss.explainer_id) {
                        ids.push(miss.explainer_id.clone());
                    }
                }
                ids
            })
            .unwrap_or_default();

        let (lessons, cards, open_misconceptions) = self.read(|conn| {
            let live_mastery = live_mastery_sql("e", now);
            let mut lessons = Vec::new();

            if explainer.is_some() || subject.is_some() || topic.is_some() {
                let mut stmt = conn.prepare(&format!(
                    "SELECT e.id, e.title, e.current_version, e.summary, e.body_text,
                            t.name, {live_mastery},
                            COALESCE((SELECT CASE WHEN q.created_at >= ?7 THEN q.missed_concepts_json END
                                      FROM quiz_attempts q WHERE q.explainer_id = e.id
                                      ORDER BY q.created_at DESC, q.rowid DESC LIMIT 1), '[]')
                     FROM explainers e
                     {SCOPE_JOINS}
                     WHERE ?1 IS NULL AND e.kind != 'cheatsheet' AND {SCOPE_FILTER}
                     ORDER BY {live_mastery} ASC, e.updated_at DESC, e.rowid DESC",
                ))?;
                lessons = stmt
                    .query_map(
                        params![
                            None::<i64>,
                            explainer,
                            subject,
                            subject_slug,
                            topic,
                            topic_slug,
                            missed_since
                        ],
                        row_to_lesson,
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
            } else if !exam_explainer_ids.is_empty() {
                for eid in &exam_explainer_ids {
                    if let Some(row) = conn
                        .query_row(
                            &format!(
                                "SELECT e.id, e.title, e.current_version, e.summary, e.body_text,
                                        t.name, {live_mastery},
                                        COALESCE((SELECT CASE WHEN q.created_at >= ?2 THEN q.missed_concepts_json END
                                                  FROM quiz_attempts q WHERE q.explainer_id = e.id
                                                  ORDER BY q.created_at DESC, q.rowid DESC LIMIT 1), '[]')
                                 FROM explainers e
                                 {SCOPE_JOINS}
                                 WHERE e.id = ?1 AND e.kind != 'cheatsheet'"
                            ),
                            params![eid, missed_since],
                            row_to_lesson,
                        )
                        .optional()?
                    {
                        lessons.push(row);
                    }
                }
            }

            let mut cards = Vec::new();
            if explainer.is_some() || subject.is_some() || topic.is_some() {
                let mut stmt = conn.prepare(&format!(
                    "SELECT f.explainer_id, f.front, f.back, f.hint, f.interval_days, f.lapses,
                            f.due_at, f.last_reviewed_at
                     FROM flashcards f
                     JOIN explainers e ON e.id = f.explainer_id
                     {SCOPE_JOINS}
                     WHERE ?1 IS NULL AND e.kind != 'cheatsheet' AND {SCOPE_FILTER}
                     ORDER BY f.due_at ASC, f.lapses DESC, f.rowid ASC",
                ))?;
                cards = stmt
                    .query_map(
                        params![None::<i64>, explainer, subject, subject_slug, topic, topic_slug],
                        row_to_card,
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
            } else if !exam_explainer_ids.is_empty() {
                let mut stmt = conn.prepare(
                    "SELECT f.explainer_id, f.front, f.back, f.hint, f.interval_days, f.lapses,
                            f.due_at, f.last_reviewed_at
                     FROM flashcards f
                     JOIN explainers e ON e.id = f.explainer_id
                     WHERE f.explainer_id = ?1 AND e.kind != 'cheatsheet'
                     ORDER BY f.due_at ASC, f.lapses DESC, f.rowid ASC",
                )?;
                for eid in &exam_explainer_ids {
                    for row in stmt.query_map(params![eid], row_to_card)? {
                        cards.push(row?);
                    }
                }
            }

            let mut open = Vec::new();
            if explainer.is_some() || subject.is_some() || topic.is_some() {
                let mut stmt = conn.prepare(&format!(
                    "SELECT m.id, m.explainer_id, m.concept, m.wrong_belief, m.correction,
                            m.hits, m.last_hit_at, m.resolved_at
                     FROM misconceptions m
                     JOIN explainers e ON e.id = m.explainer_id
                     {SCOPE_JOINS}
                     WHERE m.resolved_at IS NULL AND ?1 IS NULL AND {SCOPE_FILTER}
                     ORDER BY m.hits DESC, m.last_hit_at DESC, m.id ASC",
                ))?;
                open = stmt
                    .query_map(
                        params![None::<i64>, explainer, subject, subject_slug, topic, topic_slug],
                        row_to_misconception,
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
            } else if !exam_explainer_ids.is_empty() {
                let mut stmt = conn.prepare(
                    "SELECT id, explainer_id, concept, wrong_belief, correction, hits, last_hit_at, resolved_at
                     FROM misconceptions
                     WHERE resolved_at IS NULL AND explainer_id = ?1
                     ORDER BY hits DESC, last_hit_at DESC, id ASC",
                )?;
                for eid in &exam_explainer_ids {
                    for row in stmt.query_map(params![eid], row_to_misconception)? {
                        open.push(row?);
                    }
                }
            }

            Ok((lessons, cards, open))
        })?;

        if lessons.is_empty() && cards.is_empty() && open_misconceptions.is_empty() && !has_exam_misses {
            return Err(DbError::NotFound(
                "no studied material found for this cheatsheet".to_string(),
            ));
        }

        // Collect missed concept strings from recent quizzes + completed exam.
        let mut missed_terms: Vec<String> = Vec::new();
        let mut missed_explainer_set: HashSet<String> = HashSet::new();
        for lesson in &lessons {
            let concepts: Vec<String> = serde_json::from_str(&lesson.missed_json).unwrap_or_default();
            for c in concepts {
                let trimmed = c.trim().to_string();
                if !trimmed.is_empty() && !missed_terms.contains(&trimmed) {
                    missed_terms.push(trimmed);
                }
            }
        }
        if let Some(exam) = &req.exam_result {
            for miss in &exam.misses {
                missed_explainer_set.insert(miss.explainer_id.clone());
                let concept = miss.concept.trim().to_string();
                if !concept.is_empty() && !missed_terms.contains(&concept) {
                    missed_terms.push(concept);
                }
            }
        }
        let missed_lower: Vec<String> = missed_terms.iter().map(|s| s.to_ascii_lowercase()).collect();

        // 1. Key lesson / topic summaries, prioritizing missed exam lessons and weakest mastery.
        let mut sorted_lessons: Vec<&LessonRow> = lessons.iter().collect();
        sorted_lessons.sort_by(|a, b| {
            let a_missed = missed_explainer_set.contains(&a.id);
            let b_missed = missed_explainer_set.contains(&b.id);
            b_missed
                .cmp(&a_missed)
                .then_with(|| a.mastery_score.total_cmp(&b.mastery_score))
        });
        let lesson_summaries: Vec<CheatsheetLessonSummary> = sorted_lessons
            .iter()
            .take(MAX_SUMMARIES)
            .map(|l| CheatsheetLessonSummary {
                explainer_id: l.id.clone(),
                title: l.title.clone(),
                topic_name: l.topic_name.clone(),
                mastery_score: l.mastery_score,
                summary: summarize_lesson_text(&l.summary, &l.body_text),
            })
            .collect();

        // 2. Due / lapsed / fading / missed flashcards.
        let mut ranked_cards: Vec<(u8, f64, &CardRow)> = cards
            .iter()
            .map(|c| {
                let due = c.due_at <= now;
                let lapsed = c.lapses > 0;
                let recall = retrievability(c.interval_days, c.last_reviewed_at, now);
                let fading = c.last_reviewed_at.is_some() && recall < RECALL_FADING_THRESHOLD;
                let front_low = c.front.to_ascii_lowercase();
                let back_low = c.back.to_ascii_lowercase();
                let matches_miss = missed_explainer_set.contains(&c.explainer_id)
                    || missed_lower
                        .iter()
                        .any(|m| front_low.contains(m) || back_low.contains(m));
                let priority = if matches_miss && (due || lapsed) {
                    0
                } else if matches_miss || (due && lapsed) {
                    1
                } else if due {
                    2
                } else if lapsed || fading {
                    3
                } else {
                    4
                };
                (priority, recall, c)
            })
            .collect();
        ranked_cards.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.2.lapses.cmp(&a.2.lapses))
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.due_at.cmp(&b.2.due_at))
        });
        let mut chosen_cards: Vec<CheatsheetCard> = Vec::new();
        let mut seen_fronts = HashSet::new();
        for (_, _, c) in ranked_cards {
            let key = c.front.trim().to_ascii_lowercase();
            if key.is_empty() || !seen_fronts.insert(key) {
                continue;
            }
            chosen_cards.push(CheatsheetCard {
                front: c.front.trim().to_string(),
                back: c.back.trim().to_string(),
                hint: c.hint.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                due: c.due_at <= now,
                lapsed: c.lapses > 0,
            });
            if chosen_cards.len() >= MAX_CARDS {
                break;
            }
        }

        // 3. Recorded misconceptions (open first, plus any exam misses not already covered).
        let mut chosen_traps: Vec<CheatsheetMisconception> = Vec::new();
        let mut seen_traps = HashSet::new();
        for m in &open_misconceptions {
            let key = format!(
                "{}::{}",
                m.concept.trim().to_ascii_lowercase(),
                m.wrong_belief.trim().to_ascii_lowercase()
            );
            if seen_traps.insert(key) {
                chosen_traps.push(CheatsheetMisconception {
                    concept: m.concept.trim().to_string(),
                    wrong_belief: m.wrong_belief.trim().to_string(),
                    correction: m.correction.trim().to_string(),
                    hits: m.hits,
                });
                if chosen_traps.len() >= MAX_MISCONCEPTIONS {
                    break;
                }
            }
        }
        if let Some(exam) = &req.exam_result {
            for miss in &exam.misses {
                if chosen_traps.len() >= MAX_MISCONCEPTIONS {
                    break;
                }
                let concept = miss.concept.trim();
                let picked = miss.picked.trim();
                if concept.is_empty() || picked.is_empty() {
                    continue;
                }
                let key = format!("{}::{}", concept.to_ascii_lowercase(), picked.to_ascii_lowercase());
                if !seen_traps.insert(key) {
                    continue;
                }
                // Match a correction if we have an open misconception or flashcard for this concept.
                let correction = open_misconceptions
                    .iter()
                    .find(|m| m.concept.eq_ignore_ascii_case(concept))
                    .map(|m| m.correction.clone())
                    .or_else(|| {
                        cards
                            .iter()
                            .find(|c| c.front.to_ascii_lowercase().contains(&concept.to_ascii_lowercase()))
                            .map(|c| c.back.clone())
                    })
                    .unwrap_or_else(|| {
                        if miss.prompt.trim().is_empty() {
                            format!("Review {concept} before your next quiz.")
                        } else {
                            format!("Re-check: {}", miss.prompt.trim())
                        }
                    });
                chosen_traps.push(CheatsheetMisconception {
                    concept: concept.to_string(),
                    wrong_belief: picked.to_string(),
                    correction,
                    hits: 1,
                });
            }
        }

        // 4. Self-check questions: prioritize missed concepts from saved <didactum-quiz> blocks,
        // then trap checks from open misconceptions when >= 2 options exist.
        let mut self_checks: Vec<QuizQuestion> = Vec::new();
        let mut seen_q = HashSet::new();
        let mut fallback_q: Vec<QuizQuestion> = Vec::new();
        for lesson in &sorted_lessons {
            let Some(html) = read_html(&lesson.id, lesson.version) else {
                continue;
            };
            for q in quiz::saved_questions(&html) {
                let q_key = q.q.trim().to_ascii_lowercase();
                if q_key.is_empty() || q.options.len() < 2 || q.answer >= q.options.len() {
                    continue;
                }
                let c_low = q.concept.to_ascii_lowercase();
                let is_priority = (!c_low.is_empty() && missed_lower.iter().any(|m| c_low.contains(m) || m.contains(&c_low)))
                    || open_misconceptions.iter().any(|m| m.concept.eq_ignore_ascii_case(&q.concept));
                if is_priority {
                    if seen_q.insert(q_key) {
                        self_checks.push(q);
                        if self_checks.len() >= MAX_SELF_CHECKS {
                            break;
                        }
                    }
                } else {
                    fallback_q.push(q);
                }
            }
            if self_checks.len() >= MAX_SELF_CHECKS {
                break;
            }
        }
        for q in fallback_q {
            if self_checks.len() >= MAX_SELF_CHECKS {
                break;
            }
            let q_key = q.q.trim().to_ascii_lowercase();
            if seen_q.insert(q_key) {
                self_checks.push(q);
            }
        }
        if self_checks.len() < MAX_SELF_CHECKS && !open_misconceptions.is_empty() {
            for m in &open_misconceptions {
                if self_checks.len() >= MAX_SELF_CHECKS {
                    break;
                }
                let mut options = vec![m.correction.trim().to_string(), m.wrong_belief.trim().to_string()];
                for other in &open_misconceptions {
                    if options.len() >= 4 {
                        break;
                    }
                    let text = other.wrong_belief.trim();
                    if other.id != m.id && !text.is_empty() && !options.iter().any(|o| o == text) {
                        options.push(text.to_string());
                    }
                }
                if options.len() >= 2 && options[0] != options[1] {
                    let prompt = format!("Which statement about {} holds up?", m.concept.trim());
                    let q_key = prompt.to_ascii_lowercase();
                    if seen_q.insert(q_key) {
                        self_checks.push(QuizQuestion {
                            q: prompt,
                            options,
                            answer: 0,
                            explanation: m.correction.trim().to_string(),
                            concept: m.concept.trim().to_string(),
                        });
                    }
                }
            }
        }

        let labels = cheatsheet_labels(locale);
        let scope_label = resolved
            .topic_name
            .as_deref()
            .or(resolved.subject_name.as_deref())
            .or(resolved.explainer_title.as_deref())
            .or_else(|| {
                req.exam_result
                    .as_ref()
                    .and_then(|e| e.topics.first().map(|t| t.name.as_str()))
            })
            .unwrap_or(labels.study_scope_fallback);

        let title = clean_opt(req.title.as_deref())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{scope_label} — {}", labels.badge));
        let slug = slugify(&title);

        let mut summary_parts = Vec::new();
        if !lesson_summaries.is_empty() {
            summary_parts.push(format!("{} topics/lessons", lesson_summaries.len()));
        }
        if !chosen_cards.is_empty() {
            summary_parts.push(format!("{} cards", chosen_cards.len()));
        }
        if !chosen_traps.is_empty() {
            summary_parts.push(format!("{} traps", chosen_traps.len()));
        }
        if let Some(exam) = &req.exam_result {
            summary_parts.push(format!("exam {}/{}", exam.correct, exam.total));
        }
        let summary = if summary_parts.is_empty() {
            format!("One-page study cheatsheet for {scope_label}.")
        } else {
            format!("{scope_label}: {}.", summary_parts.join(" · "))
        };

        let mut tags = vec!["cheatsheet".to_string()];
        if let Some(ref topic) = resolved.topic_name {
            tags.push(topic.clone());
        } else if let Some(ref sub) = resolved.subject_name {
            tags.push(sub.clone());
        }
        if req.exam_result.is_some() {
            tags.push("exam-review".to_string());
        }

        let html = render_cheatsheet_document(
            &title,
            resolved.subject_name.as_deref(),
            resolved.topic_name.as_deref(),
            &summary,
            &lesson_summaries,
            &[],
            &[],
            &chosen_traps,
            &chosen_cards,
            &self_checks,
            locale,
        );

        let context_digest = build_context_digest(
            CheatsheetHeader {
                title: &title,
                subject: resolved.subject_name.as_deref(),
                topic: resolved.topic_name.as_deref(),
            },
            req.exam_result.as_ref(),
            &lesson_summaries,
            &chosen_cards,
            &chosen_traps,
            &self_checks,
        );

        let source_explainer_ids = sorted_lessons.into_iter().map(|l| l.id.clone()).collect();

        Ok(SynthesizedCheatsheet {
            title,
            slug,
            summary,
            subject: resolved.subject_name,
            topic: resolved.topic_name,
            tags,
            html,
            source_explainer_ids,
            lesson_summaries,
            cards: chosen_cards,
            misconceptions: chosen_traps,
            self_checks,
            context_digest,
        })
    }

    /// Reconstructs the cheatsheet synthesis context for an existing cheatsheet explainer so an
    /// online or local model can enrich it as a new version.
    pub fn cheatsheet_enrichment_base(
        &self,
        explainer_id_or_slug: &str,
        locale: Locale,
        read_html: impl FnMut(&str, i64) -> Option<String>,
    ) -> Result<(String, SynthesizedCheatsheet), DbError> {
        let detail = self.get_explainer(explainer_id_or_slug)?;
        if detail.summary.subject_id.is_some() || detail.summary.topic_id.is_some() {
            let req = CheatsheetRequest {
                subject: detail.summary.subject_id.clone(),
                topic: detail.summary.topic_id.clone(),
                explainer_id: None,
                exam_result: None,
                title: Some(detail.summary.title.clone()),
            };
            if let Ok(base) = self.synthesize_cheatsheet(&req, locale, read_html) {
                return Ok((detail.summary.id, base));
            }
        }
        // Fallback when the cheatsheet has no subject/topic (e.g. from a cross-library Practice Exam):
        // find related source explainers from links or fall back to recent library items.
        let mut lesson_summaries = Vec::new();
        for link in &detail.links {
            if let Ok(src) = self.get_explainer(&link.target_id) {
                if src.summary.kind != ExplainerKind::Cheatsheet {
                    lesson_summaries.push(CheatsheetLessonSummary {
                        explainer_id: src.summary.id,
                        title: src.summary.title,
                        topic_name: src.summary.topic_name,
                        mastery_score: src.summary.mastery_score,
                        summary: src.summary.summary,
                    });
                }
            }
        }
        if lesson_summaries.is_empty() {
            let recent = self.list_explainers(&SearchQuery { limit: Some(6), ..Default::default() })?;
            for item in recent {
                if item.id != detail.summary.id && item.kind != ExplainerKind::Cheatsheet {
                    lesson_summaries.push(CheatsheetLessonSummary {
                        explainer_id: item.id,
                        title: item.title,
                        topic_name: item.topic_name,
                        mastery_score: item.mastery_score,
                        summary: item.summary,
                    });
                }
            }
        }
        let cards: Vec<CheatsheetCard> = detail
            .flashcards
            .iter()
            .take(MAX_CARDS)
            .map(|c| CheatsheetCard {
                front: c.front.clone(),
                back: c.back.clone(),
                hint: c.hint.clone(),
                due: true,
                lapsed: c.lapses > 0,
            })
            .collect();
        let digest = build_context_digest(
            CheatsheetHeader {
                title: &detail.summary.title,
                subject: detail.summary.subject_name.as_deref(),
                topic: detail.summary.topic_name.as_deref(),
            },
            None,
            &lesson_summaries,
            &cards,
            &[],
            &[],
        );
        let base = SynthesizedCheatsheet {
            title: detail.summary.title.clone(),
            slug: detail.summary.slug.clone(),
            summary: detail.summary.summary.clone(),
            subject: detail.summary.subject_name.clone(),
            topic: detail.summary.topic_name.clone(),
            tags: detail.summary.tags.clone(),
            html: String::new(),
            source_explainer_ids: lesson_summaries.iter().map(|l| l.explainer_id.clone()).collect(),
            lesson_summaries,
            cards,
            misconceptions: Vec::new(),
            self_checks: Vec::new(),
            context_digest: digest,
        };
        Ok((detail.summary.id, base))
    }
}

/// Parses a model's JSON enrichment payload tolerantly.
pub fn parse_cheatsheet_enrichment(val: &Value) -> CheatsheetEnrichment {
    let mut out = CheatsheetEnrichment::default();
    let Some(obj) = val.as_object() else {
        return out;
    };
    out.summary = obj
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(arr) = obj.get("synthesis").and_then(Value::as_array) {
        out.synthesis = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
            .take(8)
            .collect();
    }

    if let Some(arr) = obj.get("mnemonics").and_then(Value::as_array) {
        for item in arr.iter().take(6) {
            if let Some(m) = item.as_object() {
                let concept = quiz::first_text(m, &["concept", "topic", "term"]).unwrap_or_default();
                let hook = quiz::first_text(m, &["hook", "mnemonic", "tip", "note"]).unwrap_or_default();
                if !concept.is_empty() && !hook.is_empty() {
                    out.mnemonics.push(CheatsheetMnemonic { concept, hook });
                }
            }
        }
    }

    if let Some(arr) = obj.get("traps").and_then(Value::as_array) {
        for item in arr.iter().take(6) {
            if let Some(m) = item.as_object() {
                let concept = quiz::first_text(m, &["concept", "topic"]).unwrap_or_default();
                let wrong_belief =
                    quiz::first_text(m, &["wrongBelief", "wrong_belief", "trap", "mistake"])
                        .unwrap_or_default();
                let correction =
                    quiz::first_text(m, &["correction", "fix", "truth", "right"])
                        .unwrap_or_default();
                if !concept.is_empty() && !wrong_belief.is_empty() && !correction.is_empty() {
                    out.traps.push(CheatsheetMisconception {
                        concept,
                        wrong_belief,
                        correction,
                        hits: 1,
                    });
                }
            }
        }
    }

    if let Some(arr) = obj.get("cards").and_then(Value::as_array) {
        for item in arr.iter().take(8) {
            if let Ok(card) = quiz::normalize_card(item) {
                out.cards.push(CheatsheetCard {
                    front: card.front,
                    back: card.back,
                    hint: card.hint,
                    due: false,
                    lapsed: false,
                });
            }
        }
    }

    if let Some(arr) = obj.get("questions").and_then(Value::as_array) {
        for item in arr.iter().take(5) {
            if let Ok(q) = quiz::normalize_question(item) {
                out.questions.push(q);
            }
        }
    }
    out
}

fn clean_opt(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

fn resolve_cheatsheet_scope(
    conn: &rusqlite::Connection,
    req: &CheatsheetRequest,
) -> Result<ScopeResolution, DbError> {
    let mut subject_id = None;
    let mut subject_name = None;
    let mut topic_id = None;
    let mut topic_name = None;
    let mut explainer_id = None;
    let mut explainer_title = None;

    if let Some(sub_q) = clean_opt(req.subject.as_deref()) {
        if let Some(sid) = resolve_subject_id(conn, sub_q)? {
            let name: String = conn.query_row(
                "SELECT name FROM subjects WHERE id = ?1",
                params![sid],
                |r| r.get(0),
            )?;
            subject_id = Some(sid);
            subject_name = Some(name);
        } else {
            return Err(DbError::NotFound(format!("subject '{sub_q}' not found")));
        }
    }

    if let Some(top_q) = clean_opt(req.topic.as_deref()) {
        let slug = slugify(top_q);
        let found: Option<(String, String, String, String)> = conn
            .query_row(
                "SELECT t.id, t.name, s.id, s.name
                 FROM topics t
                 JOIN subjects s ON s.id = t.subject_id
                 WHERE (?1 IS NULL OR t.subject_id = ?1)
                   AND (t.id = ?2 OR lower(t.name) = lower(?2) OR t.slug = ?3)
                 LIMIT 1",
                params![subject_id, top_q, slug],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((tid, tname, sid, sname)) = found {
            topic_id = Some(tid);
            topic_name = Some(tname);
            subject_id = Some(sid);
            subject_name = Some(sname);
        } else {
            return Err(DbError::NotFound(format!("topic '{top_q}' not found")));
        }
    }

    if let Some(exp_q) = clean_opt(req.explainer_id.as_deref()) {
        let eid = resolve_explainer_id(conn, exp_q)?;
        let (title, sid, sname, tid, tname): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = conn.query_row(
            "SELECT e.title, e.subject_id, s.name, e.topic_id, t.name
             FROM explainers e
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id
             WHERE e.id = ?1",
            params![eid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        explainer_id = Some(eid);
        explainer_title = Some(title);
        if subject_id.is_none() {
            subject_id = sid;
            subject_name = sname;
        }
        if topic_id.is_none() {
            topic_id = tid;
            topic_name = tname;
        }
    }

    Ok(ScopeResolution {
        subject_id,
        subject_name,
        topic_id,
        topic_name,
        explainer_id,
        explainer_title,
    })
}

fn row_to_lesson(row: &rusqlite::Row<'_>) -> rusqlite::Result<LessonRow> {
    Ok(LessonRow {
        id: row.get(0)?,
        title: row.get(1)?,
        version: row.get(2)?,
        summary: row.get(3)?,
        body_text: row.get(4)?,
        topic_name: row.get(5)?,
        mastery_score: row.get(6)?,
        missed_json: row.get(7)?,
    })
}

fn row_to_card(row: &rusqlite::Row<'_>) -> rusqlite::Result<CardRow> {
    Ok(CardRow {
        explainer_id: row.get(0)?,
        front: row.get(1)?,
        back: row.get(2)?,
        hint: row.get(3)?,
        interval_days: row.get(4)?,
        lapses: row.get(5)?,
        due_at: row.get(6)?,
        last_reviewed_at: row.get(7)?,
    })
}

fn row_to_misconception(row: &rusqlite::Row<'_>) -> rusqlite::Result<Misconception> {
    Ok(Misconception {
        id: row.get(0)?,
        explainer_id: row.get(1)?,
        concept: row.get(2)?,
        wrong_belief: row.get(3)?,
        correction: row.get(4)?,
        hits: row.get(5)?,
        last_hit_at: row.get(6)?,
        resolved_at: row.get(7)?,
    })
}

fn summarize_lesson_text(summary: &str, body_text: &str) -> String {
    let clean_summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    if !clean_summary.is_empty() {
        return truncate_clean(&clean_summary, 240);
    }
    let clean_body = body_text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean_body.is_empty() {
        return String::new();
    }
    truncate_clean(&clean_body, 220)
}

fn truncate_clean(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let clipped: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", clipped.trim_end())
}

struct CheatsheetHeader<'a> {
    title: &'a str,
    subject: Option<&'a str>,
    topic: Option<&'a str>,
}

fn build_context_digest(
    header: CheatsheetHeader<'_>,
    exam: Option<&ExamResult>,
    summaries: &[CheatsheetLessonSummary],
    cards: &[CheatsheetCard],
    traps: &[CheatsheetMisconception],
    self_checks: &[QuizQuestion],
) -> String {
    let mut out = format!("Title: {}\n", header.title);
    if let Some(sub) = header.subject {
        out.push_str(&format!("Subject: {sub}\n"));
    }
    if let Some(top) = header.topic {
        out.push_str(&format!("Topic: {top}\n"));
    }
    if let Some(ex) = exam {
        out.push_str(&format!("Practice Exam Score: {}/{}\n", ex.correct, ex.total));
        for t in &ex.topics {
            out.push_str(&format!("- Topic readiness: {} ({}/{})\n", t.name, t.correct, t.total));
        }
    }
    if !summaries.is_empty() {
        out.push_str("\nStudied Summaries:\n");
        for l in summaries {
            let pct = (l.mastery_score.clamp(0.0, 1.0) * 100.0).round() as i64;
            out.push_str(&format!("- {} ({pct}%): {}\n", l.title, l.summary));
        }
    }
    if !cards.is_empty() {
        out.push_str("\nDue/Missed Cards:\n");
        for c in cards {
            out.push_str(&format!("- Q: {} | A: {}\n", c.front, c.back));
        }
    }
    if !traps.is_empty() {
        out.push_str("\nRecorded Misconceptions:\n");
        for t in traps {
            out.push_str(&format!(
                "- {} (hits={}): wrong=\"{}\" -> right=\"{}\"\n",
                t.concept, t.hits, t.wrong_belief, t.correction
            ));
        }
    }
    if !self_checks.is_empty() {
        out.push_str("\nExisting Self-Checks:\n");
        for q in self_checks {
            out.push_str(&format!("- {}\n", q.q));
        }
    }
    out
}

struct CheatsheetLabels {
    badge: &'static str,
    study_scope_fallback: &'static str,
    summaries: &'static str,
    synthesis: &'static str,
    mnemonics: &'static str,
    traps: &'static str,
    cards: &'static str,
    self_check: &'static str,
    trap_mark: &'static str,
    fix_mark: &'static str,
}

fn cheatsheet_labels(locale: Locale) -> CheatsheetLabels {
    match locale.code {
        "es" => CheatsheetLabels {
            badge: "Chuleta",
            study_scope_fallback: "Estudio",
            summaries: "Resúmenes clave",
            synthesis: "Ideas centrales",
            mnemonics: "Ganchos de memoria",
            traps: "Trampas frecuentes",
            cards: "Tarjetas clave y pendientes",
            self_check: "Autoevaluación",
            trap_mark: "Trampa",
            fix_mark: "Clave",
        },
        "zh-Hans" => CheatsheetLabels {
            badge: "速查表",
            study_scope_fallback: "学习",
            summaries: "核心摘要",
            synthesis: "核心模型",
            mnemonics: "记忆线索",
            traps: "常见误区",
            cards: "待复习与易错卡片",
            self_check: "自测题",
            trap_mark: "误区",
            fix_mark: "正解",
        },
        "hi" => CheatsheetLabels {
            badge: "सार-पत्रक",
            study_scope_fallback: "अध्ययन",
            summaries: "मुख्य सारांश",
            synthesis: "मुख्य सूत्र व मॉडल",
            mnemonics: "स्मृति संकेत",
            traps: "सामान्य भ्रांतियाँ",
            cards: "मुख्य व बकाया कार्ड",
            self_check: "स्व-जाँच",
            trap_mark: "भ्रम",
            fix_mark: "सुधार",
        },
        "ar" => CheatsheetLabels {
            badge: "ملخّص",
            study_scope_fallback: "الدراسة",
            summaries: "ملخّصات رئيسية",
            synthesis: "النماذج الذهنية",
            mnemonics: "مفاتيح التذكّر",
            traps: "أخطاء شائعة",
            cards: "بطاقات المراجعة",
            self_check: "اختبار ذاتي",
            trap_mark: "خطأ",
            fix_mark: "الصواب",
        },
        "fr" => CheatsheetLabels {
            badge: "Aide-mémoire",
            study_scope_fallback: "Étude",
            summaries: "Synthèses clés",
            synthesis: "Modèles essentiels",
            mnemonics: "Repères mémoire",
            traps: "Pièges fréquents",
            cards: "Cartes à revoir",
            self_check: "Auto-vérification",
            trap_mark: "Piège",
            fix_mark: "Correct",
        },
        "pt" => CheatsheetLabels {
            badge: "Resumo",
            study_scope_fallback: "Estudo",
            summaries: "Resumos-chave",
            synthesis: "Modelos centrais",
            mnemonics: "Ganchos de memória",
            traps: "Armadilhas comuns",
            cards: "Cartões prioritários",
            self_check: "Autoavaliação",
            trap_mark: "Armadilha",
            fix_mark: "Certo",
        },
        "de" => CheatsheetLabels {
            badge: "Spickzettel",
            study_scope_fallback: "Lernstoff",
            summaries: "Kernaussagen",
            synthesis: "Zentrale Modelle",
            mnemonics: "Merkhilfen",
            traps: "Typische Stolperfallen",
            cards: "Fällige & schwierige Karten",
            self_check: "Selbsttest",
            trap_mark: "Falle",
            fix_mark: "Richtig",
        },
        "ja" => CheatsheetLabels {
            badge: "まとめシート",
            study_scope_fallback: "学習",
            summaries: "要点まとめ",
            synthesis: "核心モデル",
            mnemonics: "記憶のフック",
            traps: "つまずきポイント",
            cards: "要復習カード",
            self_check: "セルフチェック",
            trap_mark: "誤り",
            fix_mark: "正解",
        },
        "ko" => CheatsheetLabels {
            badge: "요약 노트",
            study_scope_fallback: "학습",
            summaries: "핵심 요약",
            synthesis: "핵심 모델",
            mnemonics: "기억 훅",
            traps: "자주 틀리는 함정",
            cards: "복습 카드",
            self_check: "자가 점검",
            trap_mark: "함정",
            fix_mark: "교정",
        },
        "ru" => CheatsheetLabels {
            badge: "Шпаргалка",
            study_scope_fallback: "Учёба",
            summaries: "Ключевые тезисы",
            synthesis: "Главные модели",
            mnemonics: "Опоры памяти",
            traps: "Частые ошибки",
            cards: "Важные карточки",
            self_check: "Самопроверка",
            trap_mark: "Ошибка",
            fix_mark: "Верно",
        },
        "id" => CheatsheetLabels {
            badge: "Ringkasan",
            study_scope_fallback: "Belajar",
            summaries: "Ringkasan Inti",
            synthesis: "Konsep Utama",
            mnemonics: "Pengait Ingatan",
            traps: "Jebakan Umum",
            cards: "Kartu Prioritas",
            self_check: "Uji Mandiri",
            trap_mark: "Keliru",
            fix_mark: "Benar",
        },
        _ => CheatsheetLabels {
            badge: "Cheatsheet",
            study_scope_fallback: "Study",
            summaries: "Key Summaries",
            synthesis: "Core Mental Models",
            mnemonics: "Memory Hooks",
            traps: "Misconception Traps",
            cards: "Due & Missed Cards",
            self_check: "Self-Check",
            trap_mark: "Trap",
            fix_mark: "Fix",
        },
    }
}

const CHEATSHEET_PAGE_CSS: &str = r#"
  :root { color-scheme: dark light; }
  .dk-sheet { max-width: 52rem; margin: 0 auto; display: grid; gap: 1.15rem; }
  .dk-sheet-head {
    padding-bottom: 0.85rem;
    border-bottom: 2px solid var(--dk-accent, #f7d16c);
  }
  .dk-sheet-scope {
    display: inline-block;
    margin-bottom: 0.35rem;
    font-size: 0.78rem;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--dk-accent, #f7d16c);
  }
  .dk-sheet-head h1 { margin: 0; font-size: 1.65rem; color: var(--dk-fg, #f5f1e8); }
  .dk-sheet-sub { margin: 0.3rem 0 0; color: var(--dk-muted, #bcc7bd); font-size: 0.92rem; }
  .dk-sheet-section { display: grid; gap: 0.6rem; break-inside: avoid; }
  .dk-sheet-section h2 {
    margin: 0;
    font-size: 1.05rem;
    letter-spacing: 0.02em;
    border-bottom: 1px solid var(--dk-line, #3a4f46);
    padding-bottom: 0.25rem;
  }
  .dk-sheet-list { margin: 0; padding-inline-start: 1.2rem; display: grid; gap: 0.45rem; }
  .dk-sheet-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(15rem, 1fr));
    gap: 0.65rem;
  }
  .dk-sheet-card, .dk-trap {
    padding: 0.65rem 0.8rem;
    border: 1px solid var(--dk-line, #3a4f46);
    border-radius: var(--dk-radius-sm, 8px);
    background: var(--dk-surface, #1d312a);
    break-inside: avoid;
  }
  .dk-sheet-card-title { font-weight: 700; margin: 0 0 0.2rem; color: var(--dk-fg, #f5f1e8); }
  .dk-sheet-card-meta { font-size: 0.78rem; color: var(--dk-muted, #bcc7bd); margin-bottom: 0.25rem; }
  .dk-sheet-card p { margin: 0; font-size: 0.92rem; }
  .dk-trap { border-inline-start: 3px solid var(--dk-bad, #f7b3a2); display: grid; gap: 0.25rem; }
  .dk-trap-wrong { color: var(--dk-muted, #bcc7bd); font-size: 0.9rem; }
  .dk-trap-fix { color: var(--dk-fg, #f5f1e8); font-size: 0.92rem; }
  @media print {
    @page { margin: 11mm; }
    body { max-width: none; padding: 0; font-size: 9.5pt; line-height: 1.38; }
    .dk-no-print { display: none !important; }
    .dk-sheet { max-width: none; gap: 0.65rem; }
    .dk-sheet-head { padding-bottom: 0.4rem; border-bottom-color: #000; }
    .dk-sheet-head h1 { font-size: 15pt; }
    .dk-sheet-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 0.45rem; }
    .dk-sheet-card, .dk-trap { padding: 0.4rem 0.55rem; border-color: #999; background: #fff; }
  }
"#;

#[allow(clippy::too_many_arguments)]
fn render_cheatsheet_document(
    title: &str,
    subject: Option<&str>,
    topic: Option<&str>,
    summary: &str,
    lesson_summaries: &[CheatsheetLessonSummary],
    synthesis: &[String],
    mnemonics: &[CheatsheetMnemonic],
    traps: &[CheatsheetMisconception],
    cards: &[CheatsheetCard],
    self_checks: &[QuizQuestion],
    locale: Locale,
) -> String {
    let labels = cheatsheet_labels(locale);
    let scope_crumb = match (subject, topic) {
        (Some(s), Some(t)) => format!("{s} · {t} · {}", labels.badge),
        (Some(s), None) => format!("{s} · {}", labels.badge),
        (None, Some(t)) => format!("{t} · {}", labels.badge),
        (None, None) => labels.badge.to_string(),
    };

    let mut body = String::new();
    body.push_str("<article class=\"dk-sheet\">\n");
    body.push_str(&format!(
        "<header class=\"dk-sheet-head\">\n\
         <span class=\"dk-sheet-scope\">{}</span>\n\
         <h1 dir=\"auto\">{}</h1>\n\
         <p class=\"dk-sheet-sub\" dir=\"auto\">{}</p>\n\
         </header>\n",
        escape_html(&scope_crumb),
        escape_html(title),
        escape_html(summary)
    ));

    if !synthesis.is_empty() {
        body.push_str(&format!(
            "<section class=\"dk-sheet-section\">\n<h2>{}</h2>\n<ul class=\"dk-sheet-list\">\n",
            escape_html(labels.synthesis)
        ));
        for point in synthesis {
            body.push_str(&format!("<li dir=\"auto\">{}</li>\n", escape_html(point)));
        }
        body.push_str("</ul>\n</section>\n");
    }

    if !lesson_summaries.is_empty() {
        body.push_str(&format!(
            "<section class=\"dk-sheet-section\">\n<h2>{}</h2>\n<div class=\"dk-sheet-grid\">\n",
            escape_html(labels.summaries)
        ));
        for item in lesson_summaries {
            let pct = (item.mastery_score.clamp(0.0, 1.0) * 100.0).round() as i64;
            let meta = match item.topic_name.as_deref() {
                Some(t) => format!("{t} · {pct}%"),
                None => format!("{pct}%"),
            };
            body.push_str("<div class=\"dk-sheet-card\">\n");
            body.push_str(&format!(
                "<div class=\"dk-sheet-card-title\" dir=\"auto\">{}</div>\n",
                escape_html(&item.title)
            ));
            body.push_str(&format!(
                "<div class=\"dk-sheet-card-meta\" dir=\"auto\">{}</div>\n",
                escape_html(&meta)
            ));
            if !item.summary.is_empty() {
                body.push_str(&format!("<p dir=\"auto\">{}</p>\n", escape_html(&item.summary)));
            }
            body.push_str("</div>\n");
        }
        body.push_str("</div>\n</section>\n");
    }

    if !mnemonics.is_empty() {
        body.push_str(&format!(
            "<section class=\"dk-sheet-section\">\n<h2>{}</h2>\n<ul class=\"dk-sheet-list\">\n",
            escape_html(labels.mnemonics)
        ));
        for m in mnemonics {
            body.push_str(&format!(
                "<li dir=\"auto\"><strong>{}</strong>: {}</li>\n",
                escape_html(&m.concept),
                escape_html(&m.hook)
            ));
        }
        body.push_str("</ul>\n</section>\n");
    }

    if !traps.is_empty() {
        body.push_str(&format!(
            "<section class=\"dk-sheet-section\">\n<h2>{}</h2>\n<div class=\"dk-sheet-grid\">\n",
            escape_html(labels.traps)
        ));
        for trap in traps {
            body.push_str(&format!(
                "<div class=\"dk-trap\">\n\
                 <div class=\"dk-sheet-card-title\" dir=\"auto\">{}</div>\n\
                 <div class=\"dk-trap-wrong\" dir=\"auto\"><span>{}:</span> <s>{}</s></div>\n\
                 <div class=\"dk-trap-fix\" dir=\"auto\"><strong>{}:</strong> {}</div>\n\
                 </div>\n",
                escape_html(&trap.concept),
                escape_html(labels.trap_mark),
                escape_html(&trap.wrong_belief),
                escape_html(labels.fix_mark),
                escape_html(&trap.correction)
            ));
        }
        body.push_str("</div>\n</section>\n");
    }

    if !cards.is_empty() {
        let card_items: Vec<Value> = cards
            .iter()
            .map(|c| {
                quiz::Card {
                    front: c.front.clone(),
                    back: c.back.clone(),
                    hint: c.hint.clone(),
                }
                .to_json()
            })
            .collect();
        body.push_str(&format!(
            "<section class=\"dk-sheet-section\">\n<h2>{}</h2>\n\
             <div class=\"dk-no-print\">\n\
             <didactum-flashcards data-title=\"{}\">\n{}\n</didactum-flashcards>\n\
             </div>\n\
             <div class=\"dk-sheet-grid\">\n",
            escape_html(labels.cards),
            escape_html(title),
            quiz::json_script(&card_items)
        ));
        for c in cards {
            body.push_str("<div class=\"dk-sheet-card\">\n");
            body.push_str(&format!(
                "<div class=\"dk-sheet-card-title\" dir=\"auto\">{}</div>\n",
                escape_html(&c.front)
            ));
            body.push_str(&format!("<p dir=\"auto\">{}</p>\n", escape_html(&c.back)));
            if let Some(hint) = &c.hint {
                body.push_str(&format!(
                    "<div class=\"dk-sheet-card-meta\" dir=\"auto\">{}</div>\n",
                    escape_html(hint)
                ));
            }
            body.push_str("</div>\n");
        }
        body.push_str("</div>\n</section>\n");
    }

    if !self_checks.is_empty() {
        body.push_str(&format!(
            "<section class=\"dk-sheet-section\">\n<h2>{}</h2>\n\
             <didactum-quiz data-title=\"{}\">\n{}\n</didactum-quiz>\n\
             </section>\n",
            escape_html(labels.self_check),
            escape_html(title),
            quiz::quiz_json_script(self_checks)
        ));
    }

    body.push_str("</article>\n");

    let esc_title = escape_html(title);
    let (lang, dir) = (locale.code, locale.dir());
    format!(
        "<!doctype html>\n<html lang=\"{lang}\" dir=\"{dir}\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"color-scheme\" content=\"dark light\">\n<title>{esc_title}</title>\n<style>{CHEATSHEET_PAGE_CSS}</style>\n</head>\n<body>\n<main class=\"dk-page\">\n{body}</main>\n</body>\n</html>\n"
    )
}
