//! Misconception engine: recorded wrong beliefs, live retrievability, prerequisite backtracking,
//! Stage flashcard sync by UUID and a deterministic trap exam built without a model.

use std::collections::{HashMap, HashSet, VecDeque};

use protocol::types::{Flashcard, QuizAttempt};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::{new_id, now_secs, resolve_explainer_id, DidactumDb};
use crate::error::DbError;
use crate::recall::{live_mastery_sql, retrievability};
use crate::sm2::{
    insert_quiz_attempt, DueScope, ScopeArgs, SCOPE_FILTER, SCOPE_JOINS, SECONDS_PER_DAY,
};

/// A prerequisite whose live retrievability is below this is worth revisiting first.
const BACKTRACK_BELOW: f64 = 0.7;
const TRAP_OPTIONS_MAX: usize = 4;
/// Quiz misses older than this no longer count as recent.
const MISSED_WINDOW_DAYS: i64 = 30;
/// About five minutes of recall.
const PRACTICE_DEFAULT: usize = 20;
const EXAM_MAX: usize = 50;
/// A lesson with fewer saved quiz questions than this is topped up from its flashcards.
const EXAM_LESSON_MIN: usize = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Misconception {
    pub id: String,
    pub explainer_id: String,
    pub concept: String,
    pub wrong_belief: String,
    pub correction: String,
    pub hits: i64,
    pub last_hit_at: i64,
    pub resolved_at: Option<i64>,
}

/// A card as Stage drafted it. `uuid` is Stage's own id and stays stable across re-syncs.
#[derive(Debug, Clone)]
pub struct StageCard {
    pub uuid: String,
    pub front: String,
    pub back: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeakPrerequisite {
    pub explainer_id: String,
    pub title: String,
    /// Links walked from the starting explainer (1 = direct prerequisite).
    pub depth: u32,
    pub retrievability: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrapOption {
    pub text: String,
    /// The learner's recorded wrong belief, as opposed to a plain distractor.
    pub is_trap: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrapQuestion {
    pub misconception_id: String,
    pub explainer_id: String,
    pub concept: String,
    pub options: Vec<TrapOption>,
    pub correct_index: usize,
}

/// One thing to practise when nothing needs scheduling.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PracticeItem {
    /// A stored card, or for a missed concept with no card, a `missed:` card that is never rated.
    #[serde(flatten)]
    pub card: Flashcard,
    /// The concept was missed on the lesson's latest quiz.
    pub missed: bool,
}

/// One practice exam question. It carries no hint of which option is right.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExamQuestion {
    /// `quiz:<explainer>:<hash of the question>` or `trap:<misconception>`.
    pub id: String,
    pub explainer_id: String,
    pub explainer_title: String,
    pub concept: String,
    /// Empty for an open misconception, which asks which statement about `concept` holds up.
    pub prompt: String,
    pub options: Vec<String>,
}

/// The learner's pick, by text so that option order does not matter.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExamAnswer {
    pub id: String,
    #[serde(default)]
    pub choice: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExamMiss {
    pub id: String,
    pub explainer_id: String,
    pub concept: String,
    pub prompt: String,
    /// What the learner picked. The right answer is deliberately not part of the result.
    pub picked: String,
}

/// Readiness for one topic (or, unfiled, one subject or lesson).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicReadiness {
    pub name: String,
    pub correct: i64,
    pub total: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExamResult {
    pub correct: i64,
    pub total: i64,
    /// Weakest first.
    pub topics: Vec<TopicReadiness>,
    pub misses: Vec<ExamMiss>,
}

/// A question with what only the grader may see.
struct BankItem {
    question: ExamQuestion,
    answer: String,
    topic_key: String,
    topic_name: String,
    weight: f64,
    /// Open misconceptions a right answer clears.
    clears: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct SavedQuestion {
    prompt: String,
    options: Vec<String>,
    answer: usize,
    concept: String,
}

const CREATE_EXAM_QUIZ_INDEX_SQL: &str = "
    CREATE TABLE IF NOT EXISTS exam_quiz_index (
        explainer_id TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
        version INTEGER NOT NULL,
        items_json TEXT NOT NULL,
        PRIMARY KEY (explainer_id, version)
    )";

/// The questions of every `<didactum-quiz>` in a lesson's Study Kit HTML, in any shape the sanitizer
/// accepts (aliased keys, wrapped JSON, inline markup). Malformed ones are skipped.
fn saved_quiz_questions(html: &str) -> Vec<SavedQuestion> {
    protocol::quiz::saved_questions(html)
        .into_iter()
        .map(|q| SavedQuestion { prompt: q.q, options: q.options, answer: q.answer, concept: q.concept })
        .collect()
}

/// FNV-1a over a question's text and options: the same question keeps the same id.
fn question_hash(q: &SavedQuestion) -> u64 {
    std::iter::once(&q.prompt)
        .chain(&q.options)
        .flat_map(|s| s.bytes().chain([0]))
        .fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

fn shuffle<T>(items: &mut [T], rng: &mut u64) {
    for i in (1..items.len()).rev() {
        let j = (next_rand(rng) % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

/// A misconception's choices: the learner's wrong belief, other recorded ones from `pool`, and
/// the correction, in seeded order.
fn trap_options(m: &Misconception, pool: &[Misconception], rng: &mut u64) -> Vec<TrapOption> {
    let mut options = vec![TrapOption { text: m.wrong_belief.clone(), is_trap: true }];
    let mut seen = HashSet::from([m.wrong_belief.as_str(), m.correction.as_str()]);
    for other in pool {
        if options.len() + 1 >= TRAP_OPTIONS_MAX {
            break;
        }
        if other.id != m.id && seen.insert(other.wrong_belief.as_str()) {
            options.push(TrapOption { text: other.wrong_belief.clone(), is_trap: false });
        }
    }
    options.push(TrapOption { text: m.correction.clone(), is_trap: false });
    shuffle(&mut options, rng);
    options
}

/// Reorders so that neighbouring questions come from different lessons wherever possible.
fn interleave(items: Vec<BankItem>) -> Vec<BankItem> {
    let mut lessons: Vec<VecDeque<BankItem>> = Vec::new();
    for item in items {
        let id = &item.question.explainer_id;
        match lessons.iter_mut().find(|l| l.front().is_some_and(|f| f.question.explainer_id == *id)) {
            Some(lesson) => lesson.push_back(item),
            None => lessons.push(VecDeque::from([item])),
        }
    }
    let mut out: Vec<BankItem> = Vec::new();
    loop {
        let last = out.last().map(|i| i.question.explainer_id.as_str());
        // The fullest other lesson goes next; ties go to the one drawn first.
        let next = (0..lessons.len()).filter(|&i| !lessons[i].is_empty()).max_by_key(|&i| {
            let differs = lessons[i].front().map(|f| f.question.explainer_id.as_str()) != last;
            (differs, lessons[i].len(), std::cmp::Reverse(i))
        });
        match next.and_then(|i| lessons[i].pop_front()) {
            Some(item) => out.push(item),
            None => return out,
        }
    }
}

fn upsert_misconception(
    tx: &Connection,
    explainer_id: &str,
    concept: &str,
    wrong_belief: &str,
    correction: &str,
    now: i64,
) -> Result<(), DbError> {
    tx.execute(
        "INSERT INTO misconceptions
           (id, explainer_id, concept, wrong_belief, correction, hits, last_hit_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)
         ON CONFLICT(explainer_id, concept, wrong_belief) DO UPDATE SET
           hits = hits + 1, last_hit_at = ?6, resolved_at = NULL, correction = ?5",
        params![new_id(), explainer_id, concept, wrong_belief, correction, now],
    )?;
    Ok(())
}

fn clean(field: &str, label: &str) -> Result<String, DbError> {
    let v = field.trim();
    if v.is_empty() {
        return Err(DbError::InvalidInput(format!("{label} cannot be empty")));
    }
    Ok(v.to_string())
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

const MISCONCEPTION_COLS: &str =
    "id, explainer_id, concept, wrong_belief, correction, hits, last_hit_at, resolved_at";

/// SplitMix64 step: the exam order is a pure function of the seed.
fn next_rand(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl DidactumDb {
    /// Records a wrong belief. Seeing the same one again raises its `hits` and reopens it.
    pub fn record_misconception(
        &self,
        explainer_id_or_slug: &str,
        concept: &str,
        wrong_belief: &str,
        correction: &str,
    ) -> Result<Misconception, DbError> {
        let concept = clean(concept, "concept")?;
        let wrong_belief = clean(wrong_belief, "wrong belief")?;
        let correction = clean(correction, "correction")?;
        let now = now_secs();
        self.write_tx(|tx| {
            let explainer_id = resolve_explainer_id(tx, explainer_id_or_slug)?;
            upsert_misconception(tx, &explainer_id, &concept, &wrong_belief, &correction, now)?;
            Ok(tx.query_row(
                &format!(
                    "SELECT {MISCONCEPTION_COLS} FROM misconceptions
                     WHERE explainer_id = ?1 AND concept = ?2 AND wrong_belief = ?3"
                ),
                params![explainer_id, concept, wrong_belief],
                row_to_misconception,
            )?)
        })
    }

    /// Open misconceptions, most repeated first, optionally within one explainer.
    pub fn list_open_misconceptions(
        &self,
        explainer_id_or_slug: Option<&str>,
    ) -> Result<Vec<Misconception>, DbError> {
        self.read(|conn| {
            let explainer_id = explainer_id_or_slug
                .map(|s| resolve_explainer_id(conn, s))
                .transpose()?;
            let mut stmt = conn.prepare(
                "SELECT m.id, m.explainer_id, m.concept, m.wrong_belief, m.correction,
                        m.hits, m.last_hit_at, m.resolved_at
                 FROM misconceptions m
                 JOIN explainers e ON e.id = m.explainer_id
                 WHERE m.resolved_at IS NULL AND e.deleted_at IS NULL AND (?1 IS NULL OR m.explainer_id = ?1)
                 ORDER BY m.hits DESC, m.last_hit_at DESC, m.id ASC",
            )?;
            let rows = stmt
                .query_map(params![explainer_id], row_to_misconception)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn resolve_misconception(&self, id: &str) -> Result<(), DbError> {
        let now = now_secs();
        self.write_tx(|tx| {
            let n = tx.execute(
                "UPDATE misconceptions SET resolved_at = ?1 WHERE id = ?2",
                params![now, id],
            )?;
            if n == 0 {
                return Err(DbError::NotFound(format!("misconception '{id}' not found")));
            }
            Ok(())
        })
    }

    /// Resolves open misconceptions matching `targets` (either misconception IDs or case-insensitive
    /// `concept` names within `explainer_id_or_slug`) and returns the number of rows cleared.
    pub fn resolve_misconceptions_for(
        &self,
        explainer_id_or_slug: &str,
        targets: &[String],
    ) -> Result<usize, DbError> {
        if targets.is_empty() {
            return Ok(0);
        }
        let now = now_secs();
        self.write_tx(|tx| {
            let explainer_id = resolve_explainer_id(tx, explainer_id_or_slug)?;
            let mut cleared = 0usize;
            for raw in targets {
                let target = raw.trim();
                if target.is_empty() {
                    continue;
                }
                let by_id = tx.execute(
                    "UPDATE misconceptions SET resolved_at = ?1 WHERE id = ?2 AND resolved_at IS NULL",
                    params![now, target],
                )?;
                if by_id > 0 {
                    cleared += by_id;
                    continue;
                }
                cleared += tx.execute(
                    "UPDATE misconceptions SET resolved_at = ?1
                     WHERE explainer_id = ?2 AND LOWER(TRIM(concept)) = LOWER(?3) AND resolved_at IS NULL",
                    params![now, explainer_id, target],
                )?;
            }
            Ok(cleared)
        })
    }

    /// Syncs Stage's cards into an explainer by Stage UUID. A known UUID updates the card's text
    /// and keeps its schedule; an unknown one becomes a new card. Cards missing from `cards` stay.
    pub fn sync_stage_flashcards(
        &self,
        explainer_id_or_slug: &str,
        cards: Vec<StageCard>,
    ) -> Result<Vec<Flashcard>, DbError> {
        let mut prepared = Vec::with_capacity(cards.len());
        let mut seen = HashSet::new();
        for c in cards {
            let uuid = uuid::Uuid::parse_str(c.uuid.trim())
                .map_err(|_| DbError::InvalidInput(format!("stage card id '{}' is not a UUID", c.uuid)))?
                .to_string();
            if !seen.insert(uuid.clone()) {
                return Err(DbError::InvalidInput(format!("stage card id '{uuid}' appears twice")));
            }
            let hint = c.hint.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            prepared.push((uuid, clean(&c.front, "flashcard front")?, clean(&c.back, "flashcard back")?, hint));
        }
        let now = now_secs();
        let ids = self.write_tx(|tx| {
            let explainer_id = resolve_explainer_id(tx, explainer_id_or_slug)?;
            let mut ids = Vec::with_capacity(prepared.len());
            for (uuid, front, back, hint) in &prepared {
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT id FROM flashcards WHERE explainer_id = ?1 AND stage_uuid = ?2",
                        params![explainer_id, uuid],
                        |r| r.get(0),
                    )
                    .optional()?;
                let id = match existing {
                    Some(id) => {
                        tx.execute(
                            "UPDATE flashcards SET front = ?1, back = ?2, hint = ?3, updated_at = ?4
                             WHERE id = ?5",
                            params![front, back, hint, now, id],
                        )?;
                        tx.execute("DELETE FROM flashcards_fts WHERE flashcard_id = ?1", params![id])?;
                        id
                    }
                    None => {
                        let id = new_id();
                        tx.execute(
                            "INSERT INTO flashcards (
                                id, explainer_id, front, back, hint, stage_uuid,
                                ease_factor, interval_days, repetitions, lapses,
                                due_at, last_reviewed_at, created_at, updated_at
                             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 2.5, 0, 0, 0, ?7, NULL, ?7, ?7)",
                            params![id, explainer_id, front, back, hint, uuid, now],
                        )?;
                        id
                    }
                };
                tx.execute(
                    "INSERT INTO flashcards_fts (flashcard_id, explainer_id, front, back, hint)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id, explainer_id, front, back, hint.as_deref().unwrap_or("")],
                )?;
                ids.push(id);
            }
            Ok(ids)
        })?;
        self.read(|conn| ids.iter().map(|id| load_card(conn, id)).collect())
    }

    /// Mean live retrievability across an explainer's cards; `0.0` when it has none.
    pub fn explainer_retrievability(&self, explainer_id_or_slug: &str) -> Result<f64, DbError> {
        let now = now_secs();
        self.read(|conn| {
            let id = resolve_explainer_id(conn, explainer_id_or_slug)?;
            mean_retrievability(conn, &id, now)
        })
    }

    /// Live retrievability per explainer, for every explainer that has cards.
    pub fn retrievability_by_explainer(&self) -> Result<HashMap<String, f64>, DbError> {
        let now = now_secs();
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT f.explainer_id, f.interval_days, f.last_reviewed_at
                 FROM flashcards f
                 JOIN explainers e ON e.id = f.explainer_id
                 WHERE e.deleted_at IS NULL",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, retrievability(r.get(1)?, r.get(2)?, now))))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut sums: HashMap<String, (f64, u32)> = HashMap::new();
            for (id, r) in rows {
                let e = sums.entry(id).or_insert((0.0, 0));
                e.0 += r;
                e.1 += 1;
            }
            Ok(sums.into_iter().map(|(id, (sum, n))| (id, sum / f64::from(n))).collect())
        })
    }

    /// A drill that does not depend on the schedule: concepts missed on each lesson's latest
    /// recent quiz, then cards that are fading (retrievability below the threshold) or have
    /// lapsed, weakest first. When there is none of either, the weakest reviewed cards.
    pub fn list_practice_candidates(
        &self,
        scope: DueScope<'_>,
        limit: Option<usize>,
    ) -> Result<Vec<PracticeItem>, DbError> {
        let now = now_secs();
        let cap = limit.unwrap_or(PRACTICE_DEFAULT).clamp(1, 500);
        let cards = self.list_cards_scoped(scope)?;
        let (misses, corrections) = self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT q.explainer_id, e.title, q.missed_concepts_json, q.created_at
                 FROM quiz_attempts q
                 JOIN explainers e ON e.id = q.explainer_id
                 WHERE e.deleted_at IS NULL
                   AND q.created_at >= ?1
                   AND q.rowid = (SELECT l.rowid FROM quiz_attempts l
                                  WHERE l.explainer_id = q.explainer_id
                                  ORDER BY l.created_at DESC, l.rowid DESC LIMIT 1)
                 ORDER BY q.created_at DESC, q.rowid DESC",
            )?;
            let misses = stmt
                .query_map(params![now - MISSED_WINDOW_DAYS * SECONDS_PER_DAY], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut stmt = conn.prepare(
                "SELECT explainer_id, concept, correction FROM misconceptions WHERE resolved_at IS NULL",
            )?;
            let corrections = stmt
                .query_map([], |r| {
                    Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?.to_lowercase()), r.get(2)?))
                })?
                .collect::<Result<HashMap<(String, String), String>, _>>()?;
            Ok((misses, corrections))
        })?;

        let in_scope = self.scoped_explainer_ids(scope)?;
        let mut out: Vec<PracticeItem> = Vec::new();
        let mut taken = HashSet::new();
        for (explainer_id, title, json, at) in misses {
            if !in_scope.contains(&explainer_id) {
                continue;
            }
            let concepts: Vec<String> = serde_json::from_str(&json).unwrap_or_default();
            for concept in concepts.iter().map(|c| c.trim()).filter(|c| !c.is_empty()) {
                let needle = concept.to_lowercase();
                let own = cards.iter().find(|c| {
                    c.explainer_id == explainer_id && c.front.to_lowercase().contains(&needle)
                });
                let card = match own {
                    Some(card) => card.clone(),
                    None => Flashcard {
                        id: format!("missed:{explainer_id}:{needle}"),
                        explainer_id: explainer_id.clone(),
                        explainer_title: Some(title.clone()),
                        front: concept.to_string(),
                        back: corrections
                            .get(&(explainer_id.clone(), needle.clone()))
                            .cloned()
                            .unwrap_or_default(),
                        hint: None,
                        ease_factor: 2.5,
                        interval_days: 0,
                        repetitions: 0,
                        lapses: 0,
                        due_at: at,
                        last_reviewed_at: None,
                    },
                };
                if taken.insert(card.id.clone()) {
                    out.push(PracticeItem { card, missed: true });
                }
            }
        }

        let recall = |c: &Flashcard| retrievability(c.interval_days, c.last_reviewed_at, now);
        let mut rest: Vec<&Flashcard> = cards.iter().filter(|c| !taken.contains(&c.id)).collect();
        rest.sort_by(|a, b| recall(a).total_cmp(&recall(b)).then(b.lapses.cmp(&a.lapses)));
        let mut weak: Vec<&Flashcard> = rest
            .iter()
            .copied()
            .filter(|c| c.lapses >= 1 || (c.last_reviewed_at.is_some() && recall(c) < BACKTRACK_BELOW))
            .collect();
        if out.is_empty() && weak.is_empty() {
            weak = rest.into_iter().filter(|c| c.last_reviewed_at.is_some()).collect();
        }
        out.extend(weak.into_iter().map(|c| PracticeItem { card: c.clone(), missed: false }));
        out.truncate(cap);
        Ok(out)
    }

    /// Walks `prerequisite` links out from an explainer (breadth first, cycle safe) and returns the
    /// prerequisite with the lowest live retrievability if it is below the backtrack threshold.
    /// Ties go to the nearer one.
    pub fn weakest_prerequisite(
        &self,
        explainer_id_or_slug: &str,
    ) -> Result<Option<WeakPrerequisite>, DbError> {
        let now = now_secs();
        self.read(|conn| {
            let start = resolve_explainer_id(conn, explainer_id_or_slug)?;
            let mut stmt = conn.prepare(
                "SELECT l.target_id, e.title FROM explainer_links l
                 JOIN explainers e ON e.id = l.target_id
                 WHERE l.source_id = ?1 AND l.relation = 'prerequisite' AND e.deleted_at IS NULL
                 ORDER BY e.title ASC, e.id ASC",
            )?;
            let mut visited = HashSet::from([start.clone()]);
            let mut queue = VecDeque::from([(start, 0_u32)]);
            let mut best: Option<WeakPrerequisite> = None;
            while let Some((id, depth)) = queue.pop_front() {
                let next = stmt
                    .query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                for (pid, title) in next {
                    if !visited.insert(pid.clone()) {
                        continue;
                    }
                    let r = mean_retrievability(conn, &pid, now)?;
                    if r < BACKTRACK_BELOW && best.as_ref().is_none_or(|b| r < b.retrievability) {
                        best = Some(WeakPrerequisite {
                            explainer_id: pid.clone(),
                            title,
                            depth: depth + 1,
                            retrievability: r,
                        });
                    }
                    queue.push_back((pid, depth + 1));
                }
            }
            Ok(best)
        })
    }

    /// Builds a trap exam from open misconceptions without a model: each question offers the
    /// correction among the learner's own wrong belief and other recorded wrong beliefs. The order
    /// is fixed by `seed`; the most repeated misconceptions come first.
    pub fn forge_trap_exam(
        &self,
        explainer_id_or_slug: Option<&str>,
        count: usize,
        seed: u64,
    ) -> Result<Vec<TrapQuestion>, DbError> {
        let open = self.list_open_misconceptions(explainer_id_or_slug)?;
        let mut rng = seed;
        let mut questions = Vec::new();
        for m in open.iter().take(count.clamp(1, 50)) {
            let options = trap_options(m, &open, &mut rng);
            let correct_index = options
                .iter()
                .position(|o| !o.is_trap && o.text == m.correction)
                .unwrap_or(0);
            questions.push(TrapQuestion {
                misconception_id: m.id.clone(),
                explainer_id: m.explainer_id.clone(),
                concept: m.concept.clone(),
                options,
                correct_index,
            });
        }
        Ok(questions)
    }

    /// A practice exam across the lessons in scope: their saved quiz questions and open
    /// misconceptions, drawn by `seed` with weak, fading and recently missed ones favoured, then
    /// interleaved. `read_html` returns a lesson version's canonical Study Kit HTML.
    pub fn forge_subject_exam(
        &self,
        scope: DueScope<'_>,
        count: usize,
        seed: u64,
        read_html: impl FnMut(&str, i64) -> Option<String>,
    ) -> Result<Vec<ExamQuestion>, DbError> {
        let mut rng = seed;
        let mut drawn: Vec<(f64, BankItem)> = self
            .exam_bank(scope, &mut rng, read_html)?
            .into_iter()
            .map(|item| {
                // Weighted sampling without replacement: the smallest keys win.
                let u = ((next_rand(&mut rng) >> 11) + 1) as f64 / (1_u64 << 53) as f64;
                (-u.ln() / item.weight, item)
            })
            .collect();
        drawn.sort_by(|a, b| a.0.total_cmp(&b.0));
        drawn.truncate(count.clamp(1, EXAM_MAX));
        Ok(interleave(drawn.into_iter().map(|(_, item)| item).collect())
            .into_iter()
            .map(|item| item.question)
            .collect())
    }

    /// Grades an exam and records it in one transaction: an attempt per lesson, a misconception
    /// for each wrong pick, and the ones a right answer clears are resolved.
    pub fn submit_subject_exam(
        &self,
        scope: DueScope<'_>,
        answers: &[ExamAnswer],
        read_html: impl FnMut(&str, i64) -> Option<String>,
    ) -> Result<(ExamResult, Vec<QuizAttempt>), DbError> {
        let mut bank: HashMap<String, BankItem> = self
            .exam_bank(scope, &mut 0, read_html)?
            .into_iter()
            .map(|item| (item.question.id.clone(), item))
            .collect();
        // A question whose lesson changed meanwhile is gone from the bank and is not graded.
        let graded: Vec<(BankItem, &str)> = answers
            .iter()
            .filter_map(|a| Some((bank.remove(&a.id)?, a.choice.as_str())))
            .collect();
        if graded.is_empty() {
            return Err(DbError::InvalidInput("no exam question to grade".to_string()));
        }

        let mut result = ExamResult { correct: 0, total: 0, topics: Vec::new(), misses: Vec::new() };
        let mut topics: Vec<(&str, TopicReadiness)> = Vec::new();
        // Per lesson: right, asked, missed concepts.
        let mut lessons: Vec<(&str, i64, i64, Vec<String>)> = Vec::new();
        for (item, choice) in &graded {
            let q = &item.question;
            let right = *choice == item.answer;
            result.total += 1;
            result.correct += i64::from(right);

            let at = topics.iter().position(|(key, _)| *key == item.topic_key).unwrap_or_else(|| {
                let topic = TopicReadiness { name: item.topic_name.clone(), correct: 0, total: 0 };
                topics.push((&item.topic_key, topic));
                topics.len() - 1
            });
            topics[at].1.total += 1;
            topics[at].1.correct += i64::from(right);

            let at = lessons.iter().position(|l| l.0 == q.explainer_id).unwrap_or_else(|| {
                lessons.push((&q.explainer_id, 0, 0, Vec::new()));
                lessons.len() - 1
            });
            lessons[at].1 += i64::from(right);
            lessons[at].2 += 1;
            if !right {
                lessons[at].3.push(q.concept.clone());
                result.misses.push(ExamMiss {
                    id: q.id.clone(),
                    explainer_id: q.explainer_id.clone(),
                    concept: q.concept.clone(),
                    prompt: q.prompt.clone(),
                    picked: choice.to_string(),
                });
            }
        }
        let ratio = |t: &TopicReadiness| t.correct as f64 / t.total as f64;
        result.topics = topics.into_iter().map(|(_, t)| t).collect();
        result.topics.sort_by(|a, b| ratio(a).total_cmp(&ratio(b)).then_with(|| a.name.cmp(&b.name)));

        let now = now_secs();
        let attempts = self.write_tx(|tx| {
            for (item, choice) in &graded {
                let q = &item.question;
                if *choice == item.answer {
                    for id in &item.clears {
                        tx.execute(
                            "UPDATE misconceptions SET resolved_at = ?1 WHERE id = ?2",
                            params![now, id],
                        )?;
                    }
                } else if q.options.iter().any(|o| o == choice) {
                    upsert_misconception(tx, &q.explainer_id, &q.concept, choice, &item.answer, now)?;
                }
            }
            lessons
                .into_iter()
                .map(|(id, right, asked, missed)| insert_quiz_attempt(tx, id.to_string(), right, asked, missed, now))
                .collect::<Result<Vec<_>, _>>()
        })?;
        Ok((result, attempts))
    }

    /// Every question a scope can ask, in a stable order.
    fn exam_bank(
        &self,
        scope: DueScope<'_>,
        rng: &mut u64,
        mut read_html: impl FnMut(&str, i64) -> Option<String>,
    ) -> Result<Vec<BankItem>, DbError> {
        struct Lesson {
            id: String,
            title: String,
            version: i64,
            topic_key: String,
            topic_name: String,
            mastery: f64,
            missed_json: String,
            indexed_json: Option<String>,
        }
        let ScopeArgs { explainer, subject, subject_slug, topic, topic_slug } = ScopeArgs::new(scope);
        let now = now_secs();
        let missed_since = now - MISSED_WINDOW_DAYS * SECONDS_PER_DAY;
        let (lessons, cards, recall, open) = self.read(|conn| {
            let explainer_id = explainer
                .map(|s| resolve_explainer_id(conn, &s))
                .transpose()?;
            let has_quiz_index: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'exam_quiz_index')",
                [],
                |r| r.get(0),
            )?;
            let (index_col, index_join) = if has_quiz_index {
                (
                    "eq.items_json",
                    "LEFT JOIN exam_quiz_index eq ON eq.explainer_id = e.id AND eq.version = e.current_version",
                )
            } else {
                ("NULL", "")
            };
            let live_mastery = live_mastery_sql("e", now);
            let mut stmt = conn.prepare(&format!(
                "SELECT e.id, e.title, e.current_version, COALESCE(t.id, s.id, e.id),
                        COALESCE(t.name, s.name, e.title), {live_mastery},
                        COALESCE((SELECT CASE WHEN q.created_at >= ?7 THEN q.missed_concepts_json END
                                  FROM quiz_attempts q WHERE q.explainer_id = e.id
                                  ORDER BY q.created_at DESC, q.rowid DESC LIMIT 1), '[]'),
                        {index_col}
                 FROM explainers e
                 {SCOPE_JOINS}
                 {index_join}
                 WHERE ?1 IS NULL AND {SCOPE_FILTER}
                 ORDER BY e.created_at, e.rowid",
            ))?;
            let lessons = stmt
                .query_map(
                    params![
                        None::<i64>,
                        explainer_id,
                        subject,
                        subject_slug,
                        topic,
                        topic_slug,
                        missed_since
                    ],
                    |r| {
                        Ok(Lesson {
                            id: r.get(0)?,
                            title: r.get(1)?,
                            version: r.get(2)?,
                            topic_key: r.get(3)?,
                            topic_name: r.get(4)?,
                            mastery: r.get(5)?,
                            missed_json: r.get(6)?,
                            indexed_json: r.get(7)?,
                        })
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;

            // (id, lesson, front, back) of every card in scope, in creation order, plus recall rollup.
            let mut stmt = conn.prepare(&format!(
                "SELECT f.id, f.explainer_id, f.front, f.back, f.interval_days, f.last_reviewed_at
                 FROM flashcards f
                 JOIN explainers e ON e.id = f.explainer_id
                 {SCOPE_JOINS}
                 WHERE ?1 IS NULL AND {SCOPE_FILTER}
                 ORDER BY f.rowid",
            ))?;
            let mut cards = Vec::new();
            let mut sums: HashMap<String, (f64, u32)> = HashMap::new();
            for row in stmt.query_map(
                params![None::<i64>, explainer_id, subject, subject_slug, topic, topic_slug],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )? {
                let (id, eid, front, back, interval_days, last_reviewed_at) = row?;
                let r = retrievability(interval_days, last_reviewed_at, now);
                let entry = sums.entry(eid.clone()).or_insert((0.0, 0));
                entry.0 += r;
                entry.1 += 1;
                cards.push((id, eid, front, back));
            }
            let recall: HashMap<String, f64> = sums
                .into_iter()
                .map(|(id, (sum, n))| (id, sum / f64::from(n)))
                .collect();

            let mut stmt = conn.prepare(&format!(
                "SELECT m.id, m.explainer_id, m.concept, m.wrong_belief, m.correction,
                        m.hits, m.last_hit_at, m.resolved_at
                 FROM misconceptions m
                 JOIN explainers e ON e.id = m.explainer_id
                 {SCOPE_JOINS}
                 WHERE m.resolved_at IS NULL AND ?1 IS NULL AND {SCOPE_FILTER}
                 ORDER BY m.hits DESC, m.last_hit_at DESC, m.id ASC",
            ))?;
            let open = stmt
                .query_map(
                    params![None::<i64>, explainer_id, subject, subject_slug, topic, topic_slug],
                    row_to_misconception,
                )?
                .collect::<Result<Vec<_>, _>>()?;

            Ok((lessons, cards, recall, open))
        })?;

        let mut to_persist: Vec<(String, i64, String)> = Vec::new();
        let mut bank = Vec::new();
        let mut asked = HashSet::new();
        for lesson in &lessons {
            // A lesson without cards is judged by its mastery instead.
            let strength = recall.get(&lesson.id).copied().unwrap_or(lesson.mastery);
            let base = 1.0 + 2.0 * (1.0 - strength.clamp(0.0, 1.0));
            let missed: Vec<String> = serde_json::from_str(&lesson.missed_json).unwrap_or_default();
            let traps: Vec<&Misconception> = open.iter().filter(|m| m.explainer_id == lesson.id).collect();
            let item = |question: ExamQuestion, answer: String, weight: f64, clears: Vec<String>| {
                BankItem {
                    question,
                    answer,
                    topic_key: lesson.topic_key.clone(),
                    topic_name: lesson.topic_name.clone(),
                    weight,
                    clears,
                }
            };

            let mut covered = HashSet::new();
            let saved_items = match lesson
                .indexed_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Vec<SavedQuestion>>(raw).ok())
                .filter(|items| items.iter().all(|q| q.answer < q.options.len()))
            {
                Some(cached) => cached,
                None => match read_html(&lesson.id, lesson.version) {
                    Some(html) => {
                        let parsed = saved_quiz_questions(&html);
                        let json = serde_json::to_string(&parsed)?;
                        to_persist.push((lesson.id.clone(), lesson.version, json));
                        parsed
                    }
                    None => Vec::new(),
                },
            };
            for saved in saved_items {
                let hash = question_hash(&saved);
                if !asked.insert(hash) {
                    continue;
                }
                let answer = saved.options[saved.answer].clone();
                let concept = if saved.concept.is_empty() { saved.prompt.clone() } else { saved.concept };
                let same: Vec<&&Misconception> = traps
                    .iter()
                    .filter(|m| m.concept.eq_ignore_ascii_case(&concept) && m.correction == answer)
                    .collect();
                let mut weight = base;
                if missed.iter().any(|c| c.eq_ignore_ascii_case(&concept)) {
                    weight += 3.0;
                }
                if let Some(hits) = same.iter().map(|m| m.hits).max() {
                    weight += 3.0 + hits.min(3) as f64;
                }
                let clears: Vec<String> = same.iter().map(|m| m.id.clone()).collect();
                covered.extend(clears.iter().cloned());
                let mut options = saved.options;
                shuffle(&mut options, rng);
                let question = ExamQuestion {
                    id: format!("quiz:{}:{hash:016x}", lesson.id),
                    explainer_id: lesson.id.clone(),
                    explainer_title: lesson.title.clone(),
                    concept,
                    prompt: saved.prompt,
                    options,
                };
                bank.push(item(question, answer, weight, clears));
            }
            // Without enough quiz widgets a card is asked as a question: its front, its back among
            // the backs of other cards. Needs no model, so any lesson with cards can be examined.
            let mut have = bank.iter().filter(|b| b.question.explainer_id == lesson.id).count();
            for (id, _, front, back) in cards.iter().filter(|c| c.1 == lesson.id) {
                if have >= EXAM_LESSON_MIN {
                    break;
                }
                let (front, back) = (front.trim(), back.trim());
                if front.is_empty() || back.is_empty() {
                    continue;
                }
                let mut options = vec![back.to_string()];
                // Siblings first, then the rest of the scope.
                let others = cards.iter().filter(|c| c.1 == lesson.id).chain(cards.iter().filter(|c| c.1 != lesson.id));
                for other in others {
                    let text = other.3.trim();
                    if options.len() >= TRAP_OPTIONS_MAX {
                        break;
                    }
                    if !text.is_empty() && !options.iter().any(|o| o == text) {
                        options.push(text.to_string());
                    }
                }
                if options.len() < 2 {
                    continue;
                }
                let hash = question_hash(&SavedQuestion {
                    prompt: front.to_string(),
                    options: options.clone(),
                    answer: 0,
                    concept: String::new(),
                });
                if !asked.insert(hash) {
                    continue;
                }
                shuffle(&mut options, rng);
                let question = ExamQuestion {
                    id: format!("card:{id}"),
                    explainer_id: lesson.id.clone(),
                    explainer_title: lesson.title.clone(),
                    concept: front.to_string(),
                    prompt: front.to_string(),
                    options,
                };
                bank.push(item(question, back.to_string(), base, Vec::new()));
                have += 1;
            }
            // A misconception that a quiz question already asks about is not asked twice.
            for m in traps.iter().filter(|m| !covered.contains(&m.id)) {
                let question = ExamQuestion {
                    id: format!("trap:{}", m.id),
                    explainer_id: lesson.id.clone(),
                    explainer_title: lesson.title.clone(),
                    concept: m.concept.clone(),
                    prompt: String::new(),
                    options: trap_options(m, &open, rng).into_iter().map(|o| o.text).collect(),
                };
                let weight = base + 3.0 + m.hits.min(3) as f64;
                bank.push(item(question, m.correction.clone(), weight, vec![m.id.clone()]));
            }
        }
        if !to_persist.is_empty() {
            match self.write_tx(|tx| {
                tx.execute_batch(CREATE_EXAM_QUIZ_INDEX_SQL)?;
                for (id, version, items_json) in &to_persist {
                    tx.execute(
                        "DELETE FROM exam_quiz_index WHERE explainer_id = ?1 AND version != ?2",
                        params![id, version],
                    )?;
                    tx.execute(
                        "INSERT OR REPLACE INTO exam_quiz_index (explainer_id, version, items_json)
                         VALUES (?1, ?2, ?3)",
                        params![id, version, items_json],
                    )?;
                }
                Ok(())
            }) {
                Ok(()) => {}
                Err(DbError::Sqlite(ref err))
                    if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ReadOnly) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(bank)
    }
}

fn mean_retrievability(conn: &Connection, explainer_id: &str, now: i64) -> Result<f64, DbError> {
    let mut stmt = conn.prepare(
        "SELECT interval_days, last_reviewed_at FROM flashcards WHERE explainer_id = ?1",
    )?;
    let rs = stmt
        .query_map(params![explainer_id], |r| {
            Ok(retrievability(r.get(0)?, r.get(1)?, now))
        })?
        .collect::<Result<Vec<f64>, _>>()?;
    Ok(if rs.is_empty() { 0.0 } else { rs.iter().sum::<f64>() / rs.len() as f64 })
}

fn load_card(conn: &Connection, id: &str) -> Result<Flashcard, DbError> {
    conn.query_row(
        "SELECT f.id, f.explainer_id, e.title, f.front, f.back, f.hint,
                f.ease_factor, f.interval_days, f.repetitions, f.lapses,
                f.due_at, f.last_reviewed_at
         FROM flashcards f JOIN explainers e ON e.id = f.explainer_id WHERE f.id = ?1",
        params![id],
        |row| {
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
        },
    )
    .map_err(DbError::from)
}
