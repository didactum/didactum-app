use std::collections::{HashMap, HashSet};

use protocol::validation::slugify;
use protocol::types::{Flashcard, FlashcardRating, QuizAttempt, StudyStats};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::{
    explainer_floor, new_id, now_secs, resolve_explainer_id, stamp_after, stamp_card, stamp_explainer,
    DidactumDb,
};
use crate::error::DbError;
use crate::recall::{card_mastery_score, due_sql, live_mastery_sql, retrievability};

pub const EASE_FLOOR: f64 = 1.3;
pub const SECONDS_PER_DAY: i64 = 86_400;
/// Longest gap between reviews (100 years). Unbounded, the 22nd straight `Easy` overflows `due_at`.
pub const MAX_INTERVAL_DAYS: i64 = 36_500;

/// Input payload for creating a flashcard via [`DidactumDb::add_flashcards`].
#[derive(Debug, Clone)]
pub struct NewFlashcard {
    pub front: String,
    pub back: String,
    pub hint: Option<String>,
}

/// Scope of a due-card review: any combination narrows the deck (all must match).
/// Subject and topic accept an id, a name or a slug; the explainer an id or a slug.
#[derive(Debug, Clone, Copy, Default)]
pub struct DueScope<'a> {
    pub explainer: Option<&'a str>,
    pub subject: Option<&'a str>,
    pub topic: Option<&'a str>,
}

pub(crate) const SCOPE_JOINS: &str = "LEFT JOIN subjects s ON s.id = e.subject_id
                 LEFT JOIN topics t ON t.id = e.topic_id";
pub(crate) const SCOPE_FILTER: &str = "e.deleted_at IS NULL
                   AND (?2 IS NULL OR e.id = ?2)
                   AND (?3 IS NULL OR s.id = ?3 OR lower(s.name) = lower(?3) OR s.slug = ?4)
                   AND (?5 IS NULL OR t.id = ?5 OR lower(t.name) = lower(?5) OR t.slug = ?6)";

/// A [`DueScope`] with blanks dropped, ready to bind to [`SCOPE_FILTER`].
pub(crate) struct ScopeArgs {
    pub(crate) explainer: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) subject_slug: Option<String>,
    pub(crate) topic: Option<String>,
    pub(crate) topic_slug: Option<String>,
}

impl ScopeArgs {
    pub(crate) fn new(scope: DueScope<'_>) -> Self {
        let clean = |v: Option<&str>| v.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let subject = clean(scope.subject);
        let topic = clean(scope.topic);
        Self {
            explainer: clean(scope.explainer),
            subject_slug: subject.as_deref().map(slugify),
            topic_slug: topic.as_deref().map(slugify),
            subject,
            topic,
        }
    }
}

/// Computed next state for a single SM-2 review step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sm2Step {
    pub ease_factor: f64,
    pub interval_days: i64,
    pub repetitions: i64,
    pub lapses: i64,
    pub due_at: i64,
}

/// Prior SM-2 card state and parent explainer rollup captured before a rating, used for undo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashcardSnapshot {
    pub card_id: String,
    pub explainer_id: String,
    pub ease_factor: f64,
    pub interval_days: i64,
    pub repetitions: i64,
    pub lapses: i64,
    pub due_at: i64,
    pub last_reviewed_at: Option<i64>,
    pub explainer_mastery_score: f64,
    pub explainer_last_studied_at: Option<i64>,
}

/// A flashcard queued in a Pre-Exam Sprint, pulling forward cards due after `target_date`
/// ordered by lowest projected retrievability at the exam horizon and open misconceptions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreExamSprintItem {
    #[serde(flatten)]
    pub card: Flashcard,
    /// True when the card's normal SM-2 `due_at` falls after the exam target date.
    pub pulled_forward: bool,
    /// Projected recall probability at the exam horizon (`0.0..=1.0`).
    pub retrievability: f64,
    /// Unresolved misconceptions recorded on this card's lesson.
    pub open_traps: i64,
}

fn sm2_ease_delta(quality: i32) -> f64 {
    let d = 5.0 - f64::from(quality);
    0.1 - d * (0.08 + d * 0.02)
}

/// Pure classic SM-2 transition with an ease factor floor of `1.3` and intervals of at most
/// [`MAX_INTERVAL_DAYS`]. Out-of-range stored state is pulled back into range, not propagated.
pub fn compute_sm2(
    ease_factor: f64,
    interval_days: i64,
    repetitions: i64,
    lapses: i64,
    rating: FlashcardRating,
    now: i64,
) -> Sm2Step {
    let ease_factor = if ease_factor.is_finite() { ease_factor.max(EASE_FLOOR) } else { 2.5 };
    let interval_days = interval_days.clamp(0, MAX_INTERVAL_DAYS);
    let repetitions = repetitions.max(0);
    let lapses = lapses.max(0);
    let (next_ease, next_interval, next_reps, next_lapses) = match rating {
        FlashcardRating::Again => (
            (ease_factor + sm2_ease_delta(1)).max(EASE_FLOOR),
            1,
            0,
            lapses.saturating_add(1),
        ),
        FlashcardRating::Hard => {
            let interval = match repetitions {
                0 => 1,
                1 => 3,
                _ => ((interval_days as f64) * 1.2)
                    .round()
                    .max((interval_days + 1) as f64) as i64,
            };
            (
                (ease_factor + sm2_ease_delta(3)).max(EASE_FLOOR),
                interval,
                repetitions.saturating_add(1),
                lapses,
            )
        }
        FlashcardRating::Good => {
            let interval = match repetitions {
                0 => 1,
                1 => 6,
                _ => ((interval_days as f64) * ease_factor).round().max(1.0) as i64,
            };
            (
                (ease_factor + sm2_ease_delta(4)).max(EASE_FLOOR),
                interval,
                repetitions.saturating_add(1),
                lapses,
            )
        }
        FlashcardRating::Easy => {
            let interval = match repetitions {
                0 => 4,
                1 => 8,
                _ => ((interval_days as f64) * ease_factor * 1.3)
                    .round()
                    .max((interval_days + 1) as f64) as i64,
            };
            (
                (ease_factor + sm2_ease_delta(5)).max(EASE_FLOOR),
                interval,
                repetitions.saturating_add(1),
                lapses,
            )
        }
    };

    let next_interval = next_interval.min(MAX_INTERVAL_DAYS);
    Sm2Step {
        ease_factor: next_ease,
        interval_days: next_interval,
        repetitions: next_reps,
        lapses: next_lapses,
        due_at: now.saturating_add(next_interval * SECONDS_PER_DAY),
    }
}

impl DidactumDb {
    /// Adds flashcards to an explainer and indexes them in `flashcards_fts`.
    pub fn add_flashcards(
        &self,
        explainer_id_or_slug: &str,
        cards: Vec<NewFlashcard>,
    ) -> Result<Vec<Flashcard>, DbError> {
        let now = now_secs();
        let inserted_ids = self.write_tx(|tx| {
            let explainer_id = resolve_explainer_id(tx, explainer_id_or_slug)?;
            let mut ids = Vec::with_capacity(cards.len());
            for card in cards {
                let front = card.front.trim();
                let back = card.back.trim();
                if front.is_empty() || back.is_empty() {
                    return Err(DbError::InvalidInput(
                        "flashcard front and back cannot be empty".to_string(),
                    ));
                }
                let hint = card
                    .hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let id = new_id();
                tx.execute(
                    "INSERT INTO flashcards (
                        id, explainer_id, front, back, hint,
                        ease_factor, interval_days, repetitions, lapses,
                        due_at, last_reviewed_at, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 2.5, 0, 0, 0, ?6, NULL, ?6, ?6)",
                    params![id, explainer_id, front, back, hint, now],
                )?;
                tx.execute(
                    "INSERT INTO flashcards_fts (flashcard_id, explainer_id, front, back, hint)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        id,
                        explainer_id,
                        front,
                        back,
                        hint.as_deref().unwrap_or("")
                    ],
                )?;
                ids.push(id);
            }
            Ok(ids)
        })?;

        self.read(|conn| {
            let mut out = Vec::with_capacity(inserted_ids.len());
            for id in inserted_ids {
                out.push(load_flashcard(conn, &id)?);
            }
            Ok(out)
        })
    }

    /// Lists flashcards due at or before now, optionally filtered to a single explainer.
    pub fn list_due_flashcards(
        &self,
        explainer_id_or_slug: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<Flashcard>, DbError> {
        self.list_due_flashcards_scoped(
            DueScope {
                explainer: explainer_id_or_slug,
                ..DueScope::default()
            },
            limit,
        )
    }

    /// Lists flashcards due at or before now within a subject, topic and/or explainer, filtered
    /// in SQL so the cap applies to the scoped deck rather than to the whole library.
    pub fn list_due_flashcards_scoped(
        &self,
        scope: DueScope<'_>,
        limit: Option<usize>,
    ) -> Result<Vec<Flashcard>, DbError> {
        let cap = limit.unwrap_or(100).clamp(1, 500) as i64;
        self.query_cards(scope, Some(now_secs()), cap)
    }

    /// Builds the Pre-Exam Sprint queue for `scope` against `target_date` (defaulting to the
    /// active syllabus's `target_date`). Pulls forward cards whose `due_at` falls after
    /// `target_date` alongside cards due before the exam, ordered by lowest projected
    /// retrievability at the exam horizon, then most open misconceptions, then most lapses.
    pub fn pre_exam_sprint(
        &self,
        scope: DueScope<'_>,
        target_date: Option<i64>,
        limit: Option<usize>,
    ) -> Result<Vec<PreExamSprintItem>, DbError> {
        let now = now_secs();
        let target_date = match target_date {
            Some(ts) => ts,
            None => {
                let active: Option<i64> = self
                    .read(|conn| {
                        conn.query_row(
                            "SELECT target_date FROM syllabi WHERE is_active = 1 LIMIT 1",
                            [],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(DbError::from)
                    })?
                    .flatten();
                match active {
                    Some(ts) => ts,
                    None => return Ok(Vec::new()),
                }
            }
        };
        let cap = limit.unwrap_or(100).clamp(1, 500);
        let cards = self.list_cards_scoped(scope)?;
        if cards.is_empty() {
            return Ok(Vec::new());
        }
        let trap_counts: HashMap<String, i64> = self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT explainer_id, COUNT(*) FROM misconceptions
                 WHERE resolved_at IS NULL
                 GROUP BY explainer_id",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                .collect::<Result<HashMap<_, _>, _>>()?;
            Ok(rows)
        })?;

        let horizon = target_date.max(now);
        let mut items: Vec<PreExamSprintItem> = cards
            .into_iter()
            .map(|card| {
                let r = retrievability(card.interval_days, card.last_reviewed_at, horizon);
                let open_traps = trap_counts.get(&card.explainer_id).copied().unwrap_or(0);
                let pulled_forward = card.due_at > target_date;
                PreExamSprintItem {
                    card,
                    pulled_forward,
                    retrievability: r,
                    open_traps,
                }
            })
            .collect();

        items.sort_by(|a, b| {
            a.retrievability
                .total_cmp(&b.retrievability)
                .then_with(|| b.open_traps.cmp(&a.open_traps))
                .then_with(|| b.card.lapses.cmp(&a.card.lapses))
                .then_with(|| a.card.due_at.cmp(&b.card.due_at))
                .then_with(|| a.card.id.cmp(&b.card.id))
        });
        items.truncate(cap);
        Ok(items)
    }

    /// How many flashcards are due at or before now, across the whole library.
    pub fn count_due_flashcards(&self) -> Result<i64, DbError> {
        let now = now_secs();
        self.read(|conn| count_due(conn, now))
    }

    /// The earliest `due_at` still in the future: when the due count next grows by itself.
    pub fn next_flashcard_due_at(&self) -> Result<Option<i64>, DbError> {
        let now = now_secs();
        self.read(|conn| {
            Ok(conn.query_row(
                &format!(
                    "SELECT MIN(f.due_at)
                     FROM flashcards f
                     JOIN explainers e ON e.id = f.explainer_id
                     WHERE e.deleted_at IS NULL AND NOT ({})",
                    due_sql("f", 1)
                ),
                params![now],
                |r| r.get(0),
            )?)
        })
    }

    /// The lesson the learner worked on last: most recently studied, else most recently changed.
    pub fn last_active_explainer_id(&self) -> Result<Option<String>, DbError> {
        self.read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT id FROM explainers
                     WHERE deleted_at IS NULL
                     ORDER BY COALESCE(last_studied_at, updated_at) DESC, rowid DESC
                     LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?)
        })
    }

    /// Every card in scope, due or not.
    pub(crate) fn list_cards_scoped(&self, scope: DueScope<'_>) -> Result<Vec<Flashcard>, DbError> {
        self.query_cards(scope, None, -1)
    }

    fn query_cards(
        &self,
        scope: DueScope<'_>,
        due_by: Option<i64>,
        cap: i64,
    ) -> Result<Vec<Flashcard>, DbError> {
        let ScopeArgs { explainer, subject, subject_slug, topic, topic_slug } = ScopeArgs::new(scope);
        self.read(|conn| {
            let explainer_id = explainer
                .map(|s| resolve_explainer_id(conn, &s))
                .transpose()?;
            let due = due_sql("f", 1);
            let mut stmt = conn.prepare(&format!(
                "SELECT f.id, f.explainer_id, e.title, f.front, f.back, f.hint,
                        f.ease_factor, f.interval_days, f.repetitions, f.lapses,
                        f.due_at, f.last_reviewed_at
                 FROM flashcards f
                 JOIN explainers e ON e.id = f.explainer_id
                 {SCOPE_JOINS}
                 WHERE (?1 IS NULL OR {due}) AND {SCOPE_FILTER}
                 ORDER BY f.due_at ASC, f.created_at ASC, f.rowid ASC
                 LIMIT ?7"
            ))?;
            let rows = stmt
                .query_map(
                    params![due_by, explainer_id, subject, subject_slug, topic, topic_slug, cap],
                    row_to_flashcard,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Ids of the explainers a scope covers, with or without cards.
    pub(crate) fn scoped_explainer_ids(&self, scope: DueScope<'_>) -> Result<HashSet<String>, DbError> {
        let ScopeArgs { explainer, subject, subject_slug, topic, topic_slug } = ScopeArgs::new(scope);
        self.read(|conn| {
            let explainer_id = explainer
                .map(|s| resolve_explainer_id(conn, &s))
                .transpose()?;
            // `?1` is unused here; binding it keeps the numbering shared with the card query.
            let mut stmt = conn.prepare(&format!(
                "SELECT e.id FROM explainers e {SCOPE_JOINS} WHERE ?1 IS NULL AND {SCOPE_FILTER}"
            ))?;
            let ids = stmt
                .query_map(
                    params![None::<i64>, explainer_id, subject, subject_slug, topic, topic_slug],
                    |r| r.get(0),
                )?
                .collect::<Result<HashSet<String>, _>>()?;
            Ok(ids)
        })
    }

    /// Applies an SM-2 rating to `flashcard_id` and rolls up parent explainer
    /// `mastery_score` and `last_studied_at`.
    pub fn rate_flashcard(
        &self,
        flashcard_id: &str,
        rating: FlashcardRating,
    ) -> Result<Flashcard, DbError> {
        self.rate_flashcard_with_snapshot(flashcard_id, rating)
            .map(|(card, _)| card)
    }

    /// Applies an SM-2 rating to `flashcard_id`, returning the updated card alongside the exact
    /// pre-rating snapshot needed to undo the transition transactionally.
    pub fn rate_flashcard_with_snapshot(
        &self,
        flashcard_id: &str,
        rating: FlashcardRating,
    ) -> Result<(Flashcard, FlashcardSnapshot), DbError> {
        let snapshot = self.write_tx(|tx| {
            let (
                explainer_id,
                ease,
                interval,
                reps,
                lapses,
                due_at,
                last_reviewed_at,
                explainer_mastery_score,
                explainer_last_studied_at,
            ): (
                String,
                f64,
                i64,
                i64,
                i64,
                i64,
                Option<i64>,
                f64,
                Option<i64>,
            ) = tx
                .query_row(
                    "SELECT f.explainer_id, f.ease_factor, f.interval_days, f.repetitions, f.lapses,
                            f.due_at, f.last_reviewed_at, e.mastery_score, e.last_studied_at
                     FROM flashcards f
                     JOIN explainers e ON e.id = f.explainer_id
                     WHERE f.id = ?1 AND e.deleted_at IS NULL",
                    params![flashcard_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                            row.get(7)?,
                            row.get(8)?,
                        ))
                    },
                )
                .optional()?
                .ok_or_else(|| DbError::NotFound(format!("flashcard '{flashcard_id}' not found")))?;

            let snapshot = FlashcardSnapshot {
                card_id: flashcard_id.to_string(),
                explainer_id: explainer_id.clone(),
                ease_factor: ease,
                interval_days: interval,
                repetitions: reps,
                lapses,
                due_at,
                last_reviewed_at,
                explainer_mastery_score,
                explainer_last_studied_at,
            };

            let now = stamp_card(tx, flashcard_id)?;
            let step = compute_sm2(ease, interval, reps, lapses, rating, now);
            tx.execute(
                "UPDATE flashcards
                 SET ease_factor = ?1,
                     interval_days = ?2,
                     repetitions = ?3,
                     lapses = ?4,
                     due_at = ?5,
                     last_reviewed_at = ?6,
                     updated_at = ?6
                 WHERE id = ?7",
                params![
                    step.ease_factor,
                    step.interval_days,
                    step.repetitions,
                    step.lapses,
                    step.due_at,
                    now,
                    flashcard_id,
                ],
            )?;

            // Roll up parent explainer mastery across all its flashcards.
            let mut stmt = tx.prepare(
                "SELECT repetitions, ease_factor, last_reviewed_at
                 FROM flashcards WHERE explainer_id = ?1",
            )?;
            let scores: Vec<f64> = stmt
                .query_map(params![explainer_id], |row| {
                    let r: i64 = row.get(0)?;
                    let e: f64 = row.get(1)?;
                    let lr: Option<i64> = row.get(2)?;
                    Ok(card_mastery_score(r, e, lr))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);

            let avg_mastery = if scores.is_empty() {
                0.0
            } else {
                scores.iter().sum::<f64>() / (scores.len() as f64)
            };

            tx.execute(
                "UPDATE explainers
                 SET mastery_score = ?1, last_studied_at = ?2, updated_at = ?2
                 WHERE id = ?3",
                params![avg_mastery, now, explainer_id],
            )?;

            Ok(snapshot)
        })?;

        let card = self.read(|conn| load_flashcard(conn, flashcard_id))?;
        Ok((card, snapshot))
    }

    /// Transactionally restores a flashcard's exact SM-2 state and parent explainer rollup
    /// (`mastery_score` and `last_studied_at`) from a prior snapshot.
    pub fn undo_flashcard_rating(
        &self,
        snapshot: &FlashcardSnapshot,
    ) -> Result<Flashcard, DbError> {
        if !snapshot.ease_factor.is_finite() || snapshot.ease_factor <= 0.0 {
            return Err(DbError::InvalidInput(
                "snapshot easeFactor must be finite and positive".to_string(),
            ));
        }
        if snapshot.interval_days < 0 || snapshot.repetitions < 0 || snapshot.lapses < 0 {
            return Err(DbError::InvalidInput(
                "snapshot counts must be non-negative".to_string(),
            ));
        }
        if !snapshot.explainer_mastery_score.is_finite()
            || !(0.0..=1.0).contains(&snapshot.explainer_mastery_score)
        {
            return Err(DbError::InvalidInput(
                "snapshot explainerMasteryScore must be between 0.0 and 1.0".to_string(),
            ));
        }

        self.write_tx(|tx| {
            let actual_explainer_id: String = tx
                .query_row(
                    "SELECT f.explainer_id
                     FROM flashcards f
                     JOIN explainers e ON e.id = f.explainer_id
                     WHERE f.id = ?1 AND e.deleted_at IS NULL",
                    params![snapshot.card_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| {
                    DbError::NotFound(format!("flashcard '{}' not found", snapshot.card_id))
                })?;

            if actual_explainer_id != snapshot.explainer_id {
                return Err(DbError::InvalidInput(
                    "snapshot explainerId does not match flashcard".to_string(),
                ));
            }

            let now = stamp_card(tx, &snapshot.card_id)?;
            tx.execute(
                "UPDATE flashcards
                 SET ease_factor = ?1,
                     interval_days = ?2,
                     repetitions = ?3,
                     lapses = ?4,
                     due_at = ?5,
                     last_reviewed_at = ?6,
                     updated_at = ?7
                 WHERE id = ?8",
                params![
                    snapshot.ease_factor,
                    snapshot.interval_days,
                    snapshot.repetitions,
                    snapshot.lapses,
                    snapshot.due_at,
                    snapshot.last_reviewed_at,
                    now,
                    snapshot.card_id,
                ],
            )?;

            tx.execute(
                "UPDATE explainers
                 SET mastery_score = ?1,
                     last_studied_at = ?2,
                     updated_at = ?3
                 WHERE id = ?4",
                params![
                    snapshot.explainer_mastery_score,
                    snapshot.explainer_last_studied_at,
                    now,
                    actual_explainer_id,
                ],
            )?;

            Ok(())
        })?;

        self.read(|conn| load_flashcard(conn, &snapshot.card_id))
    }

    /// Records a quiz attempt and updates the parent explainer's `mastery_score` and `last_studied_at`.
    pub fn record_quiz_attempt(
        &self,
        explainer_id_or_slug: &str,
        correct_count: i64,
        total_count: i64,
        missed_concepts: Vec<String>,
    ) -> Result<QuizAttempt, DbError> {
        if total_count <= 0 || correct_count < 0 || correct_count > total_count {
            return Err(DbError::InvalidInput(
                "quiz counts must satisfy 0 <= correct_count <= total_count and total_count > 0"
                    .to_string(),
            ));
        }
        let now = now_secs();
        self.write_tx(|tx| {
            let explainer_id = resolve_explainer_id(tx, explainer_id_or_slug)?;
            insert_quiz_attempt(tx, explainer_id, correct_count, total_count, missed_concepts, now)
        })
    }

    /// Directly logs a mastery score (`0.0..=1.0`, or `0..=100` normalized) on an explainer.
    pub fn log_mastery(&self, explainer_id_or_slug: &str, score: f64) -> Result<f64, DbError> {
        if !score.is_finite() || score < 0.0 {
            return Err(DbError::InvalidInput(
                "mastery score must be finite and non-negative".to_string(),
            ));
        }
        let normalized = if score > 1.0 {
            (score / 100.0).clamp(0.0, 1.0)
        } else {
            score.clamp(0.0, 1.0)
        };

        self.write_tx(|tx| {
            let explainer_id = resolve_explainer_id(tx, explainer_id_or_slug)?;
            let now = stamp_explainer(tx, &explainer_id)?;
            tx.execute(
                "UPDATE explainers
                 SET mastery_score = ?1, last_studied_at = ?2, updated_at = ?2
                 WHERE id = ?3",
                params![normalized, now, explainer_id],
            )?;
            Ok(normalized)
        })
    }

    /// Returns aggregate knowledge-base study statistics.
    pub fn get_study_stats(&self) -> Result<StudyStats, DbError> {
        let now = now_secs();
        self.read(|conn| {
            let total_explainers: i64 =
                conn.query_row("SELECT COUNT(*) FROM explainers WHERE deleted_at IS NULL", [], |r| r.get(0))?;
            let total_subjects: i64 =
                conn.query_row("SELECT COUNT(*) FROM subjects", [], |r| r.get(0))?;
            let total_flashcards: i64 = conn.query_row(
                "SELECT COUNT(*) FROM flashcards f JOIN explainers e ON e.id = f.explainer_id WHERE e.deleted_at IS NULL",
                [],
                |r| r.get(0),
            )?;
            let due_flashcards = count_due(conn, now)?;
            let average_mastery: f64 = conn.query_row(
                &format!(
                    "SELECT COALESCE(AVG({}), 0.0) FROM explainers e WHERE e.deleted_at IS NULL",
                    live_mastery_sql("e", now)
                ),
                [],
                |r| r.get(0),
            )?;
            let total_quizzes_taken: i64 = conn.query_row(
                "SELECT COUNT(*) FROM quiz_attempts q JOIN explainers e ON e.id = q.explainer_id WHERE e.deleted_at IS NULL",
                [],
                |r| r.get(0),
            )?;

            Ok(StudyStats {
                total_explainers,
                total_subjects,
                total_flashcards,
                due_flashcards,
                average_mastery,
                total_quizzes_taken,
            })
        })
    }
}

/// Logs one attempt against a resolved explainer id and rolls its score into the mastery.
pub(crate) fn insert_quiz_attempt(
    tx: &Connection,
    explainer_id: String,
    correct_count: i64,
    total_count: i64,
    missed_concepts: Vec<String>,
    now: i64,
) -> Result<QuizAttempt, DbError> {
    let score = (correct_count as f64 / total_count as f64).clamp(0.0, 1.0);
    let attempt_id = new_id();
    let missed_json = serde_json::to_string(&missed_concepts)?;
    let (current_mastery, last_studied): (f64, Option<i64>) = tx.query_row(
        "SELECT mastery_score, last_studied_at FROM explainers WHERE id = ?1",
        params![explainer_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let now = stamp_after(now, explainer_floor(tx, &explainer_id)?);

    tx.execute(
        "INSERT INTO quiz_attempts
         (id, explainer_id, score, correct_count, total_count, missed_concepts_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![attempt_id, explainer_id, score, correct_count, total_count, missed_json, now],
    )?;

    let updated_mastery = if last_studied.is_none() && current_mastery == 0.0 {
        score
    } else {
        (current_mastery * 0.4 + score * 0.6).clamp(0.0, 1.0)
    };

    tx.execute(
        "UPDATE explainers
         SET mastery_score = ?1, last_studied_at = ?2, updated_at = ?2
         WHERE id = ?3",
        params![updated_mastery, now, explainer_id],
    )?;
    Ok(QuizAttempt {
        id: attempt_id,
        explainer_id,
        score,
        correct_count,
        total_count,
        missed_concepts,
        created_at: now,
    })
}

/// Cards due at or before `now`: the one count behind the Dock badge, Library total and stats.
fn count_due(conn: &Connection, now: i64) -> Result<i64, DbError> {
    Ok(conn.query_row(
        &format!(
            "SELECT COUNT(*)
             FROM flashcards f
             JOIN explainers e ON e.id = f.explainer_id
             WHERE e.deleted_at IS NULL AND {}",
            due_sql("f", 1)
        ),
        params![now],
        |r| r.get(0),
    )?)
}

fn row_to_flashcard(row: &rusqlite::Row<'_>) -> rusqlite::Result<Flashcard> {
    Ok(Flashcard {
        id: row.get(0)?,
        explainer_id: row.get(1)?,
        explainer_title: row.get(2)?,
        front: row.get(3)?,
        back: row.get(4)?,
        hint: row.get(5)?,
        ease_factor: row.get(6)?,
        interval_days: row.get(7)?,
        repetitions: row.get(8)?,
        lapses: row.get(9)?,
        due_at: row.get(10)?,
        last_reviewed_at: row.get(11)?,
    })
}

fn load_flashcard(conn: &Connection, id: &str) -> Result<Flashcard, DbError> {
    conn.query_row(
        "SELECT f.id, f.explainer_id, e.title, f.front, f.back, f.hint,
                f.ease_factor, f.interval_days, f.repetitions, f.lapses,
                f.due_at, f.last_reviewed_at
         FROM flashcards f
         JOIN explainers e ON e.id = f.explainer_id
         WHERE f.id = ?1 AND e.deleted_at IS NULL",
        params![id],
        row_to_flashcard,
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("flashcard '{id}' not found")))
}
