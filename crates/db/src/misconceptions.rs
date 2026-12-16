//! Misconception engine: recorded wrong beliefs, live retrievability, prerequisite backtracking,
//! Stage flashcard sync by UUID and a deterministic trap exam built without a model.

use std::collections::{HashMap, HashSet, VecDeque};

use protocol::types::Flashcard;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::{new_id, now_secs, resolve_explainer_id, DidactumDb};
use crate::error::DbError;
use crate::sm2::{DueScope, SECONDS_PER_DAY};

/// A prerequisite whose live retrievability is below this is worth revisiting first.
const BACKTRACK_BELOW: f64 = 0.7;
const TRAP_OPTIONS_MAX: usize = 4;
/// Quiz misses older than this no longer count as recent.
const MISSED_WINDOW_DAYS: i64 = 30;
/// About five minutes of recall.
const PRACTICE_DEFAULT: usize = 20;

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

/// Probability of recalling a card now: `0.9` at its due date, decaying as `0.9^(elapsed/interval)`.
/// A card never reviewed is `0.0`; a clock that ran backwards counts as just reviewed.
pub fn retrievability(interval_days: i64, last_reviewed_at: Option<i64>, now: i64) -> f64 {
    let Some(last) = last_reviewed_at else { return 0.0 };
    let elapsed_days = (now.saturating_sub(last)).max(0) as f64 / SECONDS_PER_DAY as f64;
    let stability = interval_days.max(1) as f64;
    0.9_f64.powf(elapsed_days / stability).clamp(0.0, 1.0)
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
            tx.execute(
                "INSERT INTO misconceptions
                   (id, explainer_id, concept, wrong_belief, correction, hits, last_hit_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)
                 ON CONFLICT(explainer_id, concept, wrong_belief) DO UPDATE SET
                   hits = hits + 1, last_hit_at = ?6, resolved_at = NULL, correction = ?5",
                params![new_id(), explainer_id, concept, wrong_belief, correction, now],
            )?;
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
            let mut stmt = conn.prepare(&format!(
                "SELECT {MISCONCEPTION_COLS} FROM misconceptions
                 WHERE resolved_at IS NULL AND (?1 IS NULL OR explainer_id = ?1)
                 ORDER BY hits DESC, last_hit_at DESC, id ASC"
            ))?;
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
            let mut stmt = conn.prepare("SELECT explainer_id, interval_days, last_reviewed_at FROM flashcards")?;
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
                 WHERE q.created_at >= ?1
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
                 WHERE l.source_id = ?1 AND l.relation = 'prerequisite'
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
            let mut options = vec![TrapOption { text: m.wrong_belief.clone(), is_trap: true }];
            let mut seen: HashMap<&str, ()> = HashMap::from([
                (m.wrong_belief.as_str(), ()),
                (m.correction.as_str(), ()),
            ]);
            for other in &open {
                if options.len() + 1 >= TRAP_OPTIONS_MAX {
                    break;
                }
                if other.id != m.id && seen.insert(other.wrong_belief.as_str(), ()).is_none() {
                    options.push(TrapOption { text: other.wrong_belief.clone(), is_trap: false });
                }
            }
            options.push(TrapOption { text: m.correction.clone(), is_trap: false });
            // Fisher-Yates on the seeded stream.
            for i in (1..options.len()).rev() {
                let j = (next_rand(&mut rng) % (i as u64 + 1)) as usize;
                options.swap(i, j);
            }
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
