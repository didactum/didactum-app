use std::collections::HashMap;

use protocol::types::{Subject, Topic};
use protocol::validation::slugify;
use rusqlite::{params, Connection, OptionalExtension};

use crate::db::{
    new_id, now_secs, resolve_subject_id, sync_explainer_fts_many, DidactumDb,
};
use crate::error::DbError;

impl DidactumDb {
    /// Creates or updates a subject identified by its slugified name.
    pub fn upsert_subject(
        &self,
        name: &str,
        color: Option<&str>,
        icon: Option<&str>,
        sort_order: Option<i64>,
    ) -> Result<Subject, DbError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidInput("subject name cannot be empty".to_string()));
        }
        let now = now_secs();
        let slug = slugify(trimmed);

        let subject_id = self.write_tx(|tx| {
            if let Some(existing_id) = resolve_subject_id(tx, trimmed)? {
                tx.execute(
                    "UPDATE subjects
                     SET name = ?1,
                         color = COALESCE(?2, color),
                         icon = COALESCE(?3, icon),
                         sort_order = COALESCE(?4, sort_order),
                         updated_at = ?5
                     WHERE id = ?6",
                    params![trimmed, color, icon, sort_order, now, existing_id],
                )?;
                let affected = query_explainer_ids_by_subject(tx, &existing_id)?;
                sync_explainer_fts_many(tx, &affected)?;
                Ok(existing_id)
            } else {
                let id = new_id();
                tx.execute(
                    "INSERT INTO subjects (id, slug, name, color, icon, sort_order, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                    params![
                        id,
                        slug,
                        trimmed,
                        color.unwrap_or("#F7D16C"),
                        icon.unwrap_or("book"),
                        sort_order.unwrap_or(0),
                        now,
                    ],
                )?;
                Ok(id)
            }
        })?;

        self.read(|conn| load_subject(conn, &subject_id))
    }

    /// Creates or updates a topic under the given subject (by id, slug, or name).
    pub fn upsert_topic(
        &self,
        subject_id_or_name: &str,
        name: &str,
        sort_order: Option<i64>,
    ) -> Result<Topic, DbError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidInput("topic name cannot be empty".to_string()));
        }
        let now = now_secs();
        let slug = slugify(trimmed);

        let topic_id = self.write_tx(|tx| {
            let subject_id = resolve_subject_id(tx, subject_id_or_name)?.ok_or_else(|| {
                DbError::NotFound(format!("subject '{subject_id_or_name}' not found"))
            })?;

            let existing_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM topics WHERE subject_id = ?1 AND slug = ?2 LIMIT 1",
                    params![subject_id, slug],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(id) = existing_id {
                tx.execute(
                    "UPDATE topics
                     SET name = ?1,
                         sort_order = COALESCE(?2, sort_order),
                         updated_at = ?3
                     WHERE id = ?4",
                    params![trimmed, sort_order, now, id],
                )?;
                let affected = query_explainer_ids_by_topic(tx, &id)?;
                sync_explainer_fts_many(tx, &affected)?;
                Ok(id)
            } else {
                let id = new_id();
                tx.execute(
                    "INSERT INTO topics (id, subject_id, slug, name, sort_order, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![id, subject_id, slug, trimmed, sort_order.unwrap_or(0), now],
                )?;
                Ok(id)
            }
        })?;

        self.read(|conn| load_topic(conn, &topic_id))
    }

    /// Lists all subjects with nested topics, explainer counts, and topic mastery percentages.
    pub fn list_subjects_tree(&self) -> Result<Vec<Subject>, DbError> {
        self.read(load_subjects_tree)
    }

    /// Renames a subject and refreshes `explainer_fts` for all explainers in that subject.
    pub fn rename_subject(&self, id_or_slug: &str, new_name: &str) -> Result<Subject, DbError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidInput("subject name cannot be empty".to_string()));
        }
        let new_slug = slugify(trimmed);
        let now = now_secs();

        let subject_id = self.write_tx(|tx| {
            let subject_id = resolve_subject_id(tx, id_or_slug)?
                .ok_or_else(|| DbError::NotFound(format!("subject '{id_or_slug}' not found")))?;

            let conflict: Option<String> = tx
                .query_row(
                    "SELECT id FROM subjects WHERE slug = ?1 AND id != ?2 LIMIT 1",
                    params![new_slug, subject_id],
                    |row| row.get(0),
                )
                .optional()?;
            if conflict.is_some() {
                return Err(DbError::Conflict(format!(
                    "another subject with slug '{new_slug}' already exists"
                )));
            }

            tx.execute(
                "UPDATE subjects SET name = ?1, slug = ?2, updated_at = ?3 WHERE id = ?4",
                params![trimmed, new_slug, now, subject_id],
            )?;
            let affected = query_explainer_ids_by_subject(tx, &subject_id)?;
            sync_explainer_fts_many(tx, &affected)?;
            Ok(subject_id)
        })?;

        self.read(|conn| load_subject(conn, &subject_id))
    }

    /// Renames a topic and refreshes `explainer_fts` for all explainers in that topic.
    pub fn rename_topic(&self, id: &str, new_name: &str) -> Result<Topic, DbError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidInput("topic name cannot be empty".to_string()));
        }
        let new_slug = slugify(trimmed);
        let now = now_secs();

        self.write_tx(|tx| {
            let subject_id: String = tx
                .query_row(
                    "SELECT subject_id FROM topics WHERE id = ?1 LIMIT 1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| DbError::NotFound(format!("topic '{id}' not found")))?;

            let conflict: Option<String> = tx
                .query_row(
                    "SELECT id FROM topics WHERE subject_id = ?1 AND slug = ?2 AND id != ?3 LIMIT 1",
                    params![subject_id, new_slug, id],
                    |row| row.get(0),
                )
                .optional()?;
            if conflict.is_some() {
                return Err(DbError::Conflict(format!(
                    "another topic with slug '{new_slug}' already exists in this subject"
                )));
            }

            tx.execute(
                "UPDATE topics SET name = ?1, slug = ?2, updated_at = ?3 WHERE id = ?4",
                params![trimmed, new_slug, now, id],
            )?;
            let affected = query_explainer_ids_by_topic(tx, id)?;
            sync_explainer_fts_many(tx, &affected)?;
            Ok(())
        })?;

        self.read(|conn| load_topic(conn, id))
    }

    /// Deletes a subject (clearing subject/topic on explainers) and refreshes `explainer_fts`.
    pub fn delete_subject(&self, id_or_slug: &str) -> Result<(), DbError> {
        self.write_tx(|tx| {
            let subject_id = resolve_subject_id(tx, id_or_slug)?
                .ok_or_else(|| DbError::NotFound(format!("subject '{id_or_slug}' not found")))?;

            let mut stmt = tx.prepare(
                "SELECT id FROM explainers
                 WHERE subject_id = ?1
                    OR topic_id IN (SELECT id FROM topics WHERE subject_id = ?1)",
            )?;
            let affected: Vec<String> = stmt
                .query_map(params![subject_id], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);

            // Clear topic_id for explainers whose topic belonged to this subject
            tx.execute(
                "UPDATE explainers
                 SET topic_id = NULL
                 WHERE topic_id IN (SELECT id FROM topics WHERE subject_id = ?1)",
                params![subject_id],
            )?;
            tx.execute("DELETE FROM subjects WHERE id = ?1", params![subject_id])?;
            sync_explainer_fts_many(tx, &affected)?;
            Ok(())
        })
    }

    /// Deletes a topic (clearing `topic_id` on explainers) and refreshes `explainer_fts`.
    pub fn delete_topic(&self, id: &str) -> Result<(), DbError> {
        self.write_tx(|tx| {
            let affected = query_explainer_ids_by_topic(tx, id)?;
            let deleted = tx.execute("DELETE FROM topics WHERE id = ?1", params![id])?;
            if deleted == 0 {
                return Err(DbError::NotFound(format!("topic '{id}' not found")));
            }
            sync_explainer_fts_many(tx, &affected)?;
            Ok(())
        })
    }
}

fn query_explainer_ids_by_subject(conn: &Connection, subject_id: &str) -> Result<Vec<String>, DbError> {
    let mut stmt = conn.prepare("SELECT id FROM explainers WHERE subject_id = ?1")?;
    let rows = stmt
        .query_map(params![subject_id], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn query_explainer_ids_by_topic(conn: &Connection, topic_id: &str) -> Result<Vec<String>, DbError> {
    let mut stmt = conn.prepare("SELECT id FROM explainers WHERE topic_id = ?1")?;
    let rows = stmt
        .query_map(params![topic_id], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn load_subjects_tree(conn: &Connection) -> Result<Vec<Subject>, DbError> {
    let mut topic_stmt = conn.prepare(
        "SELECT t.id, t.subject_id, t.slug, t.name, t.sort_order,
                COUNT(e.id) AS explainer_count,
                COALESCE(AVG(e.mastery_score) * 100.0, 0.0) AS mastery_pct
         FROM topics t
         LEFT JOIN explainers e ON e.topic_id = t.id AND e.deleted_at IS NULL
         GROUP BY t.id
         ORDER BY t.sort_order ASC, lower(t.name) ASC",
    )?;
    let topic_rows = topic_stmt.query_map([], |row| {
        Ok(Topic {
            id: row.get(0)?,
            subject_id: row.get(1)?,
            slug: row.get(2)?,
            name: row.get(3)?,
            sort_order: row.get(4)?,
            explainer_count: row.get(5)?,
            mastery_pct: row.get(6)?,
        })
    })?;

    let mut topics_by_subject: HashMap<String, Vec<Topic>> = HashMap::new();
    for t in topic_rows {
        let topic = t?;
        topics_by_subject
            .entry(topic.subject_id.clone())
            .or_default()
            .push(topic);
    }

    let mut sub_stmt = conn.prepare(
        "SELECT s.id, s.slug, s.name, s.color, s.icon, s.sort_order,
                COUNT(e.id) AS explainer_count
         FROM subjects s
         LEFT JOIN explainers e ON e.subject_id = s.id AND e.deleted_at IS NULL
         GROUP BY s.id
         ORDER BY s.sort_order ASC, lower(s.name) ASC",
    )?;
    let subjects = sub_stmt
        .query_map([], |row| {
            let id: String = row.get(0)?;
            Ok(Subject {
                topics: topics_by_subject.remove(&id).unwrap_or_default(),
                id,
                slug: row.get(1)?,
                name: row.get(2)?,
                color: row.get(3)?,
                icon: row.get(4)?,
                sort_order: row.get(5)?,
                explainer_count: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(subjects)
}

fn load_subject(conn: &Connection, id: &str) -> Result<Subject, DbError> {
    let tree = load_subjects_tree(conn)?;
    tree.into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| DbError::NotFound(format!("subject '{id}' not found")))
}

fn load_topic(conn: &Connection, id: &str) -> Result<Topic, DbError> {
    conn.query_row(
        "SELECT t.id, t.subject_id, t.slug, t.name, t.sort_order,
                COUNT(e.id) AS explainer_count,
                COALESCE(AVG(e.mastery_score) * 100.0, 0.0) AS mastery_pct
         FROM topics t
         LEFT JOIN explainers e ON e.topic_id = t.id AND e.deleted_at IS NULL
         WHERE t.id = ?1
         GROUP BY t.id",
        params![id],
        |row| {
            Ok(Topic {
                id: row.get(0)?,
                subject_id: row.get(1)?,
                slug: row.get(2)?,
                name: row.get(3)?,
                sort_order: row.get(4)?,
                explainer_count: row.get(5)?,
                mastery_pct: row.get(6)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("topic '{id}' not found")))
}
