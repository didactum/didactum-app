//! Background lesson builds: the one record of what is being written behind the chat.
//!
//! Every state change is a compare-and-set on `state`, so of two writers exactly one wins and
//! the other gets `None` and drops its work.

use std::collections::HashSet;

use protocol::clock::now_millis;
use protocol::types::{BuildState, TrailOrigin};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::Value;

use crate::db::{new_id, DidactumDb};
use crate::error::DbError;
use crate::trail::record_trail_tx;

/// Builds one chat may have waiting or running at once.
pub const MAX_OPEN_BUILDS: usize = 4;
/// How far a chain of "change the lesson that is changing the lesson" is followed.
const MAX_CHAIN: usize = 16;
const OPEN: &str = "('queued','building','saving')";
const COLUMNS: &str = "b.id, b.conversation_id, b.message_id, b.kind, b.title, b.brief, b.request_json, \
    b.update_ref, b.source_ref, b.state, b.tries, b.faults, b.gave_way, b.not_before_ms, b.error, \
    b.explainer_id, b.version, b.passive, b.summary, b.told, b.rev, b.created_ms, b.started_ms, b.finished_ms";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBuild {
    pub conversation_id: String,
    pub kind: String,
    pub title: String,
    pub brief: String,
    pub request_json: String,
    pub update_ref: Option<String>,
    pub source_ref: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Enqueued {
    Queued(BuildRow),
    /// The same thing is already open: no second build.
    Already(BuildRow),
    Full,
}

#[derive(Debug, Clone)]
pub struct BuildRow {
    pub id: String,
    pub conversation_id: String,
    pub message_id: Option<String>,
    pub kind: String,
    pub title: String,
    pub brief: String,
    pub request_json: String,
    pub update_ref: Option<String>,
    pub source_ref: Option<String>,
    pub state: BuildState,
    pub tries: u32,
    pub faults: u32,
    pub gave_way: bool,
    pub not_before_ms: i64,
    pub error: Option<String>,
    pub explainer_id: Option<String>,
    pub version: Option<i64>,
    pub passive: bool,
    pub summary: Option<String>,
    pub told: bool,
    pub rev: i64,
    pub created_ms: i64,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
}

/// What a state change records beside the state.
#[derive(Debug, Clone, Default)]
pub struct BuildPatch {
    /// A body `make` refused.
    pub refused: bool,
    /// A server error.
    pub fault: bool,
    pub gave_way: bool,
    pub not_before_ms: Option<i64>,
    pub error: Option<String>,
}

/// What a finished build made.
#[derive(Debug, Clone)]
pub struct BuildMade {
    pub explainer_id: String,
    pub version: Option<i64>,
    pub passive: bool,
    pub summary: Option<String>,
    /// The chat's open lesson when this was asked for. The new one replaces it only if the
    /// learner has not opened something else since.
    pub expected_active: Option<String>,
}

enum Ref {
    /// The build named is not finished yet.
    Open,
    /// What to change or draw from, plus the briefs of builds on the way that never landed.
    Target {
        id: Option<String>,
        unmet: Vec<String>,
    },
}

fn read_row(r: &Row<'_>) -> rusqlite::Result<BuildRow> {
    let state: String = r.get(9)?;
    Ok(BuildRow {
        id: r.get(0)?,
        conversation_id: r.get(1)?,
        message_id: r.get(2)?,
        kind: r.get(3)?,
        title: r.get(4)?,
        brief: r.get(5)?,
        request_json: r.get(6)?,
        update_ref: r.get(7)?,
        source_ref: r.get(8)?,
        state: BuildState::parse(&state).unwrap_or(BuildState::Failed),
        tries: r.get(10)?,
        faults: r.get(11)?,
        gave_way: r.get(12)?,
        not_before_ms: r.get(13)?,
        error: r.get(14)?,
        explainer_id: r.get(15)?,
        version: r.get(16)?,
        passive: r.get(17)?,
        summary: r.get(18)?,
        told: r.get(19)?,
        rev: r.get(20)?,
        created_ms: r.get(21)?,
        started_ms: r.get(22)?,
        finished_ms: r.get(23)?,
    })
}

fn row(conn: &Connection, id: &str) -> Result<Option<BuildRow>, DbError> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM lesson_builds b WHERE b.id = ?1"),
            params![id],
            read_row,
        )
        .optional()?)
}

fn rows(
    conn: &Connection,
    tail: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<BuildRow>, DbError> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM lesson_builds b {tail}"))?;
    let found = stmt.query_map(args, read_row)?;
    Ok(found.collect::<Result<Vec<_>, _>>()?)
}

fn live_conversation(conn: &Connection, id: &str) -> Result<bool, DbError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM conversations WHERE id = ?1 AND deleted_at IS NULL",
            params![id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .is_some())
}

/// Follows a ref that may name a build to the artifact it stands for.
fn resolve(conn: &Connection, start: Option<String>) -> Result<Ref, DbError> {
    let mut current = start;
    let mut unmet = Vec::new();
    for _ in 0..MAX_CHAIN {
        let Some(id) = current.as_deref().filter(|r| r.starts_with("bld_")) else {
            unmet.reverse();
            return Ok(Ref::Target { id: current, unmet });
        };
        match row(conn, id)? {
            None => current = None,
            Some(parent) if parent.state.is_open() => return Ok(Ref::Open),
            Some(parent) if parent.state == BuildState::Done => current = parent.explainer_id,
            Some(parent) => {
                unmet.push(parent.brief);
                current = parent.update_ref;
            }
        }
    }
    unmet.reverse();
    Ok(Ref::Target { id: None, unmet })
}

/// Puts `build_id` back on the arc step this build was writing, if nothing else has taken it.
fn restore_arc_step(conn: &Connection, build: &BuildRow) -> Result<(), DbError> {
    let request: Value = serde_json::from_str(&build.request_json)?;
    let Some(step_title) = request.get("step_title").and_then(Value::as_str) else {
        return Ok(());
    };
    let raw: Option<String> = conn
        .query_row(
            "SELECT arc_json FROM conversations WHERE id = ?1",
            params![build.conversation_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(mut arc) = raw.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) else {
        return Ok(());
    };
    let Some(step) = arc
        .get_mut("steps")
        .and_then(Value::as_array_mut)
        .and_then(|steps| {
            steps.iter_mut().find(|s| {
                s.get("title").and_then(Value::as_str) == Some(step_title)
                    && s.get("artifact_id").is_none_or(Value::is_null)
                    && s.get("build_id").is_none_or(Value::is_null)
                    && s.get("done").is_none_or(Value::is_null)
            })
        })
    else {
        return Ok(());
    };
    step["build_id"] = Value::String(build.id.clone());
    conn.execute(
        "UPDATE conversations SET arc_json = ?2 WHERE id = ?1",
        params![build.conversation_id, arc.to_string()],
    )?;
    Ok(())
}

/// Settles the arc steps that name a build: a finished one gets its artifact, one that will
/// never land is free to be made again. Finishing a build writes no arc, so it cannot race a
/// turn that does.
pub(crate) fn hydrate_arc(conn: &Connection, raw: String) -> Result<String, DbError> {
    if !raw.contains("\"build_id\"") {
        return Ok(raw);
    }
    let Ok(mut arc) = serde_json::from_str::<Value>(&raw) else {
        return Ok(raw);
    };
    let Some(steps) = arc.get_mut("steps").and_then(Value::as_array_mut) else {
        return Ok(raw);
    };
    let mut changed = false;
    for step in steps.iter_mut().filter_map(Value::as_object_mut) {
        let Some(build_id) = step
            .get("build_id")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        if step.get("artifact_id").is_some_and(|a| !a.is_null()) {
            step.remove("build_id");
            changed = true;
            continue;
        }
        match row(conn, &build_id)? {
            Some(build) if build.state.is_open() => {}
            Some(BuildRow {
                state: BuildState::Done,
                explainer_id: Some(id),
                kind,
                passive,
                ..
            }) => {
                step.remove("build_id");
                step.insert("artifact_id".into(), Value::String(id));
                step.insert("kind".into(), Value::String(kind));
                step.insert("passive".into(), Value::Bool(passive));
                step.insert("learner_replied".into(), Value::Bool(false));
                changed = true;
            }
            _ => {
                step.remove("build_id");
                changed = true;
            }
        }
    }
    Ok(if changed { arc.to_string() } else { raw })
}

impl DidactumDb {
    /// Queues a build, unless the same thing is already open or the chat has its fill.
    pub fn insert_build(&self, new: NewBuild) -> Result<Enqueued, DbError> {
        self.write_tx(|tx| {
            if !live_conversation(tx, &new.conversation_id)? {
                return Err(DbError::NotFound(format!(
                    "conversation '{}' not found",
                    new.conversation_id
                )));
            }
            let open = rows(
                tx,
                &format!("WHERE b.conversation_id = ?1 AND b.state IN {OPEN}"),
                params![new.conversation_id],
            )?;
            let title = new.title.trim().to_lowercase();
            if let Some(same) = open.iter().find(|b| {
                b.kind == new.kind
                    && b.update_ref == new.update_ref
                    && b.title.trim().to_lowercase() == title
            }) {
                return Ok(Enqueued::Already(same.clone()));
            }
            if open.len() >= MAX_OPEN_BUILDS {
                return Ok(Enqueued::Full);
            }
            let id = format!("bld_{}", &new_id().replace('-', "")[..8]);
            tx.execute(
                "INSERT INTO lesson_builds
                    (id, conversation_id, kind, title, brief, request_json, update_ref, source_ref, created_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    new.conversation_id,
                    new.kind,
                    new.title,
                    new.brief,
                    new.request_json,
                    new.update_ref,
                    new.source_ref,
                    now_millis(),
                ],
            )?;
            row(tx, &id)?
                .map(Enqueued::Queued)
                .ok_or_else(|| DbError::NotFound(format!("build '{id}' not found")))
        })
    }

    pub fn get_build(&self, id: &str) -> Result<Option<BuildRow>, DbError> {
        self.read(|conn| row(conn, id))
    }

    pub fn list_builds(&self, conversation_id: &str) -> Result<Vec<BuildRow>, DbError> {
        self.read(|conn| {
            rows(
                conn,
                "WHERE b.conversation_id = ?1 ORDER BY b.created_ms, b.rowid",
                params![conversation_id],
            )
        })
    }

    /// What the tutor should hear about: everything open, and results no reply has seen.
    pub fn open_and_untold_builds(&self, conversation_id: &str) -> Result<Vec<BuildRow>, DbError> {
        self.read(|conn| {
            rows(
                conn,
                &format!(
                    "WHERE b.conversation_id = ?1 AND (b.state IN {OPEN} OR b.told = 0)
                     ORDER BY b.created_ms, b.rowid"
                ),
                params![conversation_id],
            )
        })
    }

    /// Adds to the brief of a build that is still in `state`. `None` once it has moved on.
    pub fn extend_build_brief(
        &self,
        id: &str,
        state: BuildState,
        more: &str,
    ) -> Result<Option<BuildRow>, DbError> {
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE lesson_builds SET brief = brief || char(10) || ?2, rev = rev + 1
                 WHERE id = ?1 AND state = ?3",
                params![id, more, state.as_str()],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            row(tx, id)
        })
    }

    /// The queued build waiting to change `parent_id`, if any.
    pub fn queued_update_of(&self, parent_id: &str) -> Result<Option<BuildRow>, DbError> {
        self.read(|conn| {
            Ok(rows(
                conn,
                "WHERE b.update_ref = ?1 AND b.state = 'queued' ORDER BY b.created_ms, b.rowid LIMIT 1",
                params![parent_id],
            )?
            .pop())
        })
    }

    /// Takes the oldest queued build that may run now and marks it `building`, with any ref to
    /// an earlier build replaced by what that build left behind. `busy` returns the chats with a
    /// reply in flight; it is called inside the transaction, so a row queued by a running turn
    /// is never seen without that turn.
    pub fn claim_next_build(
        &self,
        now_ms: i64,
        busy: impl FnOnce() -> HashSet<String>,
    ) -> Result<Option<BuildRow>, DbError> {
        self.write_tx(|tx| {
            let busy = busy();
            let queued = rows(
                tx,
                "JOIN conversations c ON c.id = b.conversation_id AND c.deleted_at IS NULL
                 WHERE b.state = 'queued' AND b.not_before_ms <= ?1
                 ORDER BY b.created_ms, b.rowid",
                params![now_ms],
            )?;
            if queued.is_empty() {
                return Ok(None);
            }
            // Two writers on one artifact would both publish the same next version.
            let writing: HashSet<String> = rows(
                tx,
                "WHERE b.state IN ('building','saving') AND b.update_ref IS NOT NULL",
                [],
            )?
            .into_iter()
            .filter_map(|b| b.update_ref)
            .collect();
            for build in queued {
                // Until the reply that asked is saved, only an unsaved, finished turn frees it.
                if build.message_id.is_none() && busy.contains(&build.conversation_id) {
                    continue;
                }
                if build.gave_way && !busy.is_empty() {
                    continue;
                }
                let Ref::Target { id: update, unmet } = resolve(tx, build.update_ref.clone())?
                else {
                    continue;
                };
                // A failed lesson's brief is never put in front of a quiz drawn from it.
                let Ref::Target { id: source, .. } = resolve(tx, build.source_ref.clone())? else {
                    continue;
                };
                if update.as_ref().is_some_and(|u| writing.contains(u)) {
                    continue;
                }
                let brief = unmet
                    .into_iter()
                    .chain([build.brief.clone()])
                    .collect::<Vec<_>>()
                    .join("\n");
                tx.execute(
                    "UPDATE lesson_builds
                     SET state = 'building', rev = rev + 1, started_ms = ?2,
                         update_ref = ?3, source_ref = ?4, brief = ?5
                     WHERE id = ?1 AND state = 'queued'",
                    params![build.id, now_ms, update, source, brief],
                )?;
                return row(tx, &build.id);
            }
            Ok(None)
        })
    }

    /// Moves a build from one of `from` to `to`. `None` when it was in none of them: someone
    /// else won, and the caller drops its work.
    pub fn move_build(
        &self,
        id: &str,
        from: &[BuildState],
        to: BuildState,
        patch: BuildPatch,
    ) -> Result<Option<BuildRow>, DbError> {
        let from = from
            .iter()
            .map(|s| format!("'{}'", s.as_str()))
            .collect::<Vec<_>>()
            .join(",");
        self.write_tx(|tx| {
            let finished = (!to.is_open()).then(now_millis);
            let changed = tx.execute(
                &format!(
                    "UPDATE lesson_builds
                     SET state = ?2, rev = rev + 1, tries = tries + ?3, faults = faults + ?4,
                         gave_way = MAX(gave_way, ?5), not_before_ms = COALESCE(?6, not_before_ms),
                         error = COALESCE(?7, error), finished_ms = ?8
                     WHERE id = ?1 AND state IN ({from})"
                ),
                params![
                    id,
                    to.as_str(),
                    u32::from(patch.refused),
                    u32::from(patch.fault),
                    u32::from(patch.gave_way),
                    patch.not_before_ms,
                    patch.error,
                    finished,
                ],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            row(tx, id)
        })
    }

    /// `saving` to `done` in one transaction with the chat's trail entry and open lesson. A
    /// build whose chat was deleted meanwhile is cancelled instead and returns `None`.
    pub fn finish_build(&self, id: &str, made: BuildMade) -> Result<Option<BuildRow>, DbError> {
        self.write_tx(|tx| {
            let Some(build) = row(tx, id)?.filter(|b| b.state == BuildState::Saving) else {
                return Ok(None);
            };
            if !live_conversation(tx, &build.conversation_id)? {
                tx.execute(
                    "UPDATE lesson_builds SET state = 'cancelled', rev = rev + 1, finished_ms = ?2 WHERE id = ?1",
                    params![id, now_millis()],
                )?;
                return Ok(None);
            }
            tx.execute(
                "UPDATE lesson_builds
                 SET state = 'done', rev = rev + 1, explainer_id = ?2, version = ?3, passive = ?4,
                     summary = ?5, error = NULL, finished_ms = ?6
                 WHERE id = ?1",
                params![id, made.explainer_id, made.version, made.passive, made.summary, now_millis()],
            )?;
            record_trail_tx(
                tx,
                &build.conversation_id,
                &made.explainer_id,
                made.version,
                TrailOrigin::Made,
                build.message_id.as_deref(),
            )?;
            tx.execute(
                "UPDATE conversations SET active_explainer_id = ?2
                 WHERE id = ?1 AND active_explainer_id IS ?3",
                params![build.conversation_id, made.explainer_id, made.expected_active],
            )?;
            row(tx, id)
        })
    }

    /// `failed` back to `queued` with fresh counters, and back onto its arc step.
    pub fn retry_build(&self, id: &str) -> Result<Option<BuildRow>, DbError> {
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE lesson_builds
                 SET state = 'queued', rev = rev + 1, tries = 0, faults = 0, gave_way = 0,
                     not_before_ms = 0, error = NULL, finished_ms = NULL, told = 0
                 WHERE id = ?1 AND state = 'failed'",
                params![id],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            let build = row(tx, id)?;
            if let Some(build) = &build {
                restore_arc_step(tx, build)?;
            }
            Ok(build)
        })
    }

    /// After a quit, crash or profile switch: whatever was being written starts over.
    pub fn recover_builds(&self) -> Result<usize, DbError> {
        self.write_tx(|tx| {
            Ok(tx.execute(
                "UPDATE lesson_builds SET state = 'queued', rev = rev + 1
                 WHERE state IN ('building','saving')",
                [],
            )?)
        })
    }

    /// Cancels everything a chat still has open and returns those rows. A save in flight loses
    /// too: the chat is going away, and a refused one must not go back to `building`.
    pub fn cancel_conversation_builds(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<BuildRow>, DbError> {
        self.write_tx(|tx| {
            let mut open = rows(
                tx,
                &format!("WHERE b.conversation_id = ?1 AND b.state IN {OPEN}"),
                params![conversation_id],
            )?;
            tx.execute(
                &format!(
                    "UPDATE lesson_builds SET state = 'cancelled', rev = rev + 1, finished_ms = ?2
                     WHERE conversation_id = ?1 AND state IN {OPEN}"
                ),
                params![conversation_id, now_millis()],
            )?;
            for build in &mut open {
                build.state = BuildState::Cancelled;
                build.rev += 1;
            }
            Ok(open)
        })
    }

    /// Ties builds to the saved reply that asked for them. One that already finished gives its
    /// trail entry the same reply. Returns the rows that changed.
    pub fn link_builds(&self, ids: &[String], message_id: &str) -> Result<Vec<BuildRow>, DbError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.write_tx(|tx| {
            let mut linked = Vec::new();
            for id in ids {
                let changed = tx.execute(
                    "UPDATE lesson_builds SET message_id = ?2, rev = rev + 1
                     WHERE id = ?1 AND message_id IS NULL",
                    params![id, message_id],
                )?;
                if changed == 0 {
                    continue;
                }
                let Some(build) = row(tx, id)? else {
                    continue;
                };
                if let Some(explainer_id) = &build.explainer_id {
                    tx.execute(
                        "UPDATE conversation_trail SET message_id = ?3
                         WHERE conversation_id = ?1 AND explainer_id = ?2
                           AND origin = 'made' AND message_id IS NULL",
                        params![build.conversation_id, explainer_id, message_id],
                    )?;
                }
                linked.push(build);
            }
            Ok(linked)
        })
    }

    /// The tutor has now replied knowing about everything that finished before `before_ms`.
    pub fn mark_builds_told(&self, conversation_id: &str, before_ms: i64) -> Result<(), DbError> {
        self.write_tx(|tx| {
            tx.execute(
                "UPDATE lesson_builds SET told = 1
                 WHERE conversation_id = ?1 AND told = 0 AND finished_ms IS NOT NULL AND finished_ms < ?2",
                params![conversation_id, before_ms],
            )?;
            Ok(())
        })
    }
}
