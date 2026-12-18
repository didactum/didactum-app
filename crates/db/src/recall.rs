//! The one recall truth every study surface reads: what is due, and how well a card is known.
//!
//! - **Due.** [`due_sql`] is the only place a due-at-or-before-now predicate is written. The Dock
//!   badge, Library counts, syllabus coverage, the Today session, search and stats all build their
//!   SQL from it, so they agree to the card.
//! - **Memory.** A card is known as well as it is consolidated (its repetitions and ease, stored in
//!   the explainer's `mastery_score` each time it is rated) times the chance it is still
//!   remembered ([`retrievability`], which fades from `0.9` at the due date). [`live_mastery_sql`]
//!   applies that fade where mastery is read, so the Library badge, syllabus averages, search
//!   bands and the fading-recall drill never disagree about what has slipped.

use rusqlite::functions::FunctionFlags;
use rusqlite::Connection;

use crate::sm2::SECONDS_PER_DAY;

/// Chance of recalling a card at the moment it falls due.
pub const RECALL_AT_DUE: f64 = 0.9;

/// The predicate for "`alias`'s card is due at or before the instant bound to `?idx`".
pub(crate) fn due_sql(alias: &str, idx: usize) -> String {
    format!("{alias}.due_at <= ?{idx}")
}

/// A subquery counting the cards due now in the explainer named by `explainer_col`.
pub(crate) fn due_cards_sql(explainer_col: &str, idx: usize) -> String {
    format!(
        "(SELECT COUNT(*) FROM flashcards f WHERE f.explainer_id = {explainer_col} AND {})",
        due_sql("f", idx)
    )
}

/// A condition: the explainer named by `explainer_col` has at least one card due now.
pub(crate) fn has_due_card_sql(explainer_col: &str, idx: usize) -> String {
    format!(
        "EXISTS (SELECT 1 FROM flashcards f WHERE f.explainer_id = {explainer_col} AND {})",
        due_sql("f", idx)
    )
}

/// Probability of recalling a card now: `0.9` at its due date, decaying as `0.9^(elapsed/interval)`.
/// A card never reviewed is `0.0`; a clock that ran backwards counts as just reviewed.
pub fn retrievability(interval_days: i64, last_reviewed_at: Option<i64>, now: i64) -> f64 {
    let Some(last) = last_reviewed_at else { return 0.0 };
    let elapsed_days = (now.saturating_sub(last)).max(0) as f64 / SECONDS_PER_DAY as f64;
    let stability = interval_days.max(1) as f64;
    RECALL_AT_DUE.powf(elapsed_days / stability).clamp(0.0, 1.0)
}

/// How well a card has been learned, before time fades it: grows with repetitions, scaled by ease.
/// A card never reviewed has no mastery.
pub(crate) fn card_mastery_score(repetitions: i64, ease_factor: f64, last_reviewed_at: Option<i64>) -> f64 {
    if last_reviewed_at.is_none() || repetitions <= 0 {
        return 0.0;
    }
    let base = 1.0 - 0.6_f64.powi(repetitions.min(10) as i32);
    let ease_scale = (ease_factor / 2.5).clamp(0.75, 1.05);
    (base * ease_scale).clamp(0.0, 1.0)
}

/// SQL for the mastery of the explainer `alias` as of `now`: its stored score faded by the mean
/// retrievability of its reviewed cards. An explainer with no reviewed card keeps its score.
pub(crate) fn live_mastery_sql(alias: &str, now: i64) -> String {
    format!(
        "({alias}.mastery_score * COALESCE((SELECT AVG(recall(f.interval_days, f.last_reviewed_at, {now})) \
         FROM flashcards f WHERE f.explainer_id = {alias}.id AND f.last_reviewed_at IS NOT NULL), 1.0))"
    )
}

/// Makes [`retrievability`] callable from SQL as `recall(interval_days, last_reviewed_at, now)`, so
/// queries read the same model the drills do.
pub(crate) fn register(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function(
        "recall",
        3,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let interval_days: i64 = ctx.get(0)?;
            let last_reviewed_at: Option<i64> = ctx.get(1)?;
            let now: i64 = ctx.get(2)?;
            Ok(retrievability(interval_days, last_reviewed_at, now))
        },
    )
}
