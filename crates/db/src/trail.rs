use rusqlite::{params, Connection};

use crate::db::new_id;
use crate::error::DbError;

const KIND_CHECK: &str =
    " CHECK (kind IN ('lesson', 'quiz', 'flashcards', 'explainer', 'cheatsheet'))";

type TableColumn = (i64, String, String, i64, Option<String>, i64);

fn explainers_table_info(tx: &Connection) -> Result<Vec<TableColumn>, DbError> {
    let mut stmt = tx.prepare("PRAGMA table_info(explainers)")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Applies a schema edit to `explainers` inside the caller's migration transaction,
/// re-parses via `PRAGMA writable_schema = RESET`, verifies `table_info(explainers)` is
/// unchanged, and probes a non-legacy kind insert inside a rolled-back savepoint.
/// Any error leaves the caller to roll back the migration transaction with every row intact.
pub fn apply_explainer_schema_edit(tx: &Connection, new_sql: &str) -> Result<(), DbError> {
    let before_info = explainers_table_info(tx)?;
    let cookie: i64 = tx.query_row("PRAGMA schema_version", [], |r| r.get(0))?;

    tx.execute_batch("PRAGMA writable_schema = ON;")?;
    let edit_res = (|| -> Result<(), DbError> {
        tx.execute(
            "UPDATE sqlite_schema SET sql = ?1 WHERE type = 'table' AND name = 'explainers'",
            params![new_sql],
        )?;
        tx.execute_batch(&format!("PRAGMA schema_version = {};", cookie + 1))?;
        Ok(())
    })();
    let reset_res = tx.execute_batch("PRAGMA writable_schema = RESET;");
    edit_res?;
    reset_res?;

    let after_info = explainers_table_info(tx)?;
    if after_info != before_info {
        return Err(DbError::Conflict(
            "explainers schema columns changed after edit".to_string(),
        ));
    }

    let probe_id = new_id();
    tx.execute_batch("SAVEPOINT open_kinds_probe;")?;
    let probe_res = tx.execute(
        "INSERT INTO explainers (id, slug, title, kind, created_at, updated_at)
         VALUES (?1, ?1, '', 'board', 0, 0)",
        params![probe_id],
    );
    let rollback_res = tx.execute_batch(
        "ROLLBACK TO SAVEPOINT open_kinds_probe; RELEASE SAVEPOINT open_kinds_probe;",
    );
    probe_res?;
    rollback_res?;

    Ok(())
}

pub(crate) fn open_explainer_kinds(tx: &Connection) -> Result<(), DbError> {
    let sql: String = tx.query_row(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'explainers'",
        [],
        |r| r.get(0),
    )?;
    if !sql.contains(KIND_CHECK) {
        if sql.contains("CHECK (kind") {
            return Err(DbError::Conflict(
                "explainers.kind has an unexpected CHECK".to_string(),
            ));
        }
        return Ok(());
    }
    let new_sql = sql.replace(KIND_CHECK, "");
    apply_explainer_schema_edit(tx, &new_sql)
}

/// Relabels legacy boards (`stage`-tagged lessons) and decks (`slideshow`-tagged lessons)
/// to their real kinds once the CHECK constraint has been removed (RANGE T10).
pub(crate) fn relabel_legacy_kinds(tx: &Connection) -> Result<(), DbError> {
    tx.execute_batch(
        "UPDATE explainers SET kind = 'board'
          WHERE kind = 'lesson' AND EXISTS (SELECT 1 FROM json_each(explainers.tags_json) WHERE value = 'stage');
         UPDATE explainers SET kind = 'slideshow'
          WHERE kind = 'lesson' AND EXISTS (SELECT 1 FROM json_each(explainers.tags_json) WHERE value = 'slideshow');",
    )?;
    Ok(())
}
