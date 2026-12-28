use protocol::types::{ConversationMatch, ExplainerKind, SearchHit, SearchQuery, SearchScope};
use protocol::validation::{has_unspaced_script, slugify, tokenize_raw_query};
use rusqlite::{params_from_iter, types::Value as SqlValue, Connection};

use crate::db::{now_secs, resolve_explainer_id, DidactumDb};
use crate::error::DbError;
use crate::html_text::chat_plain_text;
use crate::recall::{has_due_card_sql, live_mastery_sql, due_sql};
use crate::trail::trail_artifacts;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MasteryBand {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone)]
pub struct ParsedSearchQuery {
    pub scope: SearchScope,
    pub subject: Option<String>,
    pub topic: Option<String>,
    pub kind: Option<ExplainerKind>,
    pub tag: Option<String>,
    pub due_only: bool,
    pub pinned_only: bool,
    pub max_mastery: Option<f64>,
    pub mastery_band: Option<MasteryBand>,
    pub text_tokens: Vec<String>,
    /// FTS5 query over the tokens the `unicode61` tokenizer can segment.
    pub fts_match: Option<String>,
    /// Tokens in unsegmented or clitic-prefixed scripts (Han, Kana, Hangul,
    /// Arabic), matched as substrings: FTS5 indexes a run of Han characters as
    /// one token and `الفيزياء` as one word, so `量子` or `فيزياء` alone would
    /// never match them. ANDed with `fts_match` when both are present.
    pub substring_terms: Vec<String>,
    pub limit: usize,
}

/// Parses inline facets (`sub:`, `topic:`, `kind:`, `tag:`, `due:today`,
/// `mastery:low|medium|high`, `is:pinned`) from `query.q` and merges them with
/// explicit `SearchQuery` fields.
pub fn parse_search_query(query: &SearchQuery) -> ParsedSearchQuery {
    let mut subject = None;
    let mut topic = None;
    let mut kind = None;
    let mut tag = None;
    let mut due_only = false;
    let mut pinned_only = false;
    let mut mastery_band = None;
    let mut max_mastery = None;
    let mut text_tokens = Vec::new();

    for raw in tokenize_raw_query(&query.q) {
        if let Some((prefix, value)) = raw.split_once(':') {
            let p_lower = prefix.to_ascii_lowercase();
            let val = value.trim();
            match p_lower.as_str() {
                "sub" | "subject" if !val.is_empty() => {
                    subject = Some(val.to_string());
                    continue;
                }
                "topic" if !val.is_empty() => {
                    topic = Some(val.to_string());
                    continue;
                }
                "kind" if !val.is_empty() => {
                    if let Some(parsed) = ExplainerKind::parse(val) {
                        kind = Some(parsed);
                        continue;
                    }
                }
                "tag" if !val.is_empty() => {
                    tag = Some(val.to_string());
                    continue;
                }
                "due" if val.eq_ignore_ascii_case("today")
                    || val.eq_ignore_ascii_case("now")
                    || val.eq_ignore_ascii_case("true") =>
                {
                    due_only = true;
                    continue;
                }
                "is" if val.eq_ignore_ascii_case("pinned") => {
                    pinned_only = true;
                    continue;
                }
                "pinned" if val.eq_ignore_ascii_case("true") || val == "1" => {
                    pinned_only = true;
                    continue;
                }
                "mastery" => match val.to_ascii_lowercase().as_str() {
                    "low" => {
                        mastery_band = Some(MasteryBand::Low);
                        max_mastery = Some(0.4);
                        continue;
                    }
                    "medium" | "med" => {
                        mastery_band = Some(MasteryBand::Medium);
                        continue;
                    }
                    "high" => {
                        mastery_band = Some(MasteryBand::High);
                        continue;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        text_tokens.push(raw);
    }

    let final_max_mastery = query
        .max_mastery
        .map(|m| if m > 1.0 { (m / 100.0).clamp(0.0, 1.0) } else { m.clamp(0.0, 1.0) })
        .or(max_mastery);

    let (substring_terms, fts_tokens): (Vec<String>, Vec<String>) = text_tokens
        .iter()
        .cloned()
        .partition(|t| needs_substring_match(t));
    let fts_match = build_fts_match(&fts_tokens);

    ParsedSearchQuery {
        scope: query.scope.unwrap_or(SearchScope::All),
        subject: query.subject.clone().filter(|s| !s.trim().is_empty()).or(subject),
        topic: query.topic.clone().filter(|s| !s.trim().is_empty()).or(topic),
        kind: query.kind.or(kind),
        tag: query.tag.clone().filter(|s| !s.trim().is_empty()).or(tag),
        due_only: query.due_only || due_only,
        pinned_only: query.pinned_only || pinned_only,
        max_mastery: final_max_mastery,
        mastery_band,
        text_tokens,
        fts_match,
        substring_terms,
        limit: query.limit.unwrap_or(50).clamp(1, 500),
    }
}

/// Converts raw free-text tokens into a safe FTS5 prefix query (`"term"* ...`).
///
/// Punctuation (`C++`, `O(n^2)`, quotes, dashes, reserved operators) is quoted so
/// FTS5 never interprets it as syntax. Tokens with no alphanumeric characters are
/// dropped so empty phrases never trigger FTS5 syntax errors.
pub fn build_fts_match(tokens: &[String]) -> Option<String> {
    let mut parts = Vec::new();
    for token in tokens {
        if !token.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }
        let escaped = token.replace('"', "\"\"");
        // Combine exact (stemmed by Porter) and prefix (for partial typing) so
        // words whose Porter stem drops a suffix (e.g. "eigenvalue" -> "eigenvalu")
        // still match when queried in full, while prefixes (e.g. "eigen") match too.
        parts.push(format!("(\"{escaped}\" OR \"{escaped}\"*)"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" AND "))
    }
}

/// True for a token the FTS5 `unicode61` tokenizer cannot usefully segment:
/// it contains Han, Hiragana, Katakana, Hangul, Arabic, or Thai letters.
pub fn needs_substring_match(token: &str) -> bool {
    has_unspaced_script(token)
}

/// One `(col LIKE ? OR ...)` group per term, ANDed, with `%`/`_`/`\` escaped so
/// a term always matches literally. `None` when there are no terms.
fn substring_clause(columns: &[&str], terms: &[String], params: &mut Vec<SqlValue>) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    let groups: Vec<String> = terms
        .iter()
        .map(|term| {
            let escaped = term
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            params.push(SqlValue::Text(format!("%{escaped}%")));
            let idx = params.len();
            let ors: Vec<String> = columns
                .iter()
                .map(|c| format!("{c} LIKE ?{idx} ESCAPE '\\'"))
                .collect();
            format!("({})", ors.join(" OR "))
        })
        .collect();
    Some(groups.join(" AND "))
}

/// Substring match for `parsed.substring_terms` over every indexed explainer
/// column; the query must join `explainer_fts`.
pub(crate) fn append_explainer_substring(
    parsed: &ParsedSearchQuery,
    clauses: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
) {
    clauses.extend(substring_clause(
        &[
            "explainer_fts.title",
            "explainer_fts.summary",
            "explainer_fts.tags",
            "explainer_fts.subject_name",
            "explainer_fts.topic_name",
            "explainer_fts.body",
        ],
        &parsed.substring_terms,
        params,
    ));
}

impl ParsedSearchQuery {
    /// True when the query carries free text of either kind.
    pub fn has_text(&self) -> bool {
        self.fts_match.is_some() || !self.substring_terms.is_empty()
    }
}

/// Appends SQL `WHERE` conditions and bound parameters for explainer facets.
pub(crate) fn append_explainer_filters(
    parsed: &ParsedSearchQuery,
    now: i64,
    clauses: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
) {
    clauses.push("e.deleted_at IS NULL".to_string());
    if let Some(ref sub) = parsed.subject {
        let trimmed = sub.trim();
        let slug = slugify(trimmed);
        let idx1 = params.len() + 1;
        params.push(SqlValue::Text(trimmed.to_string()));
        let idx2 = params.len() + 1;
        params.push(SqlValue::Text(slug));
        clauses.push(format!(
            "(s.id = ?{idx1} OR lower(s.name) = lower(?{idx1}) OR s.slug = ?{idx2})"
        ));
    }

    if let Some(ref top) = parsed.topic {
        let trimmed = top.trim();
        let slug = slugify(trimmed);
        let idx1 = params.len() + 1;
        params.push(SqlValue::Text(trimmed.to_string()));
        let idx2 = params.len() + 1;
        params.push(SqlValue::Text(slug));
        clauses.push(format!(
            "(t.id = ?{idx1} OR lower(t.name) = lower(?{idx1}) OR t.slug = ?{idx2})"
        ));
    }

    if let Some(kind) = parsed.kind {
        let idx = params.len() + 1;
        params.push(SqlValue::Text(kind.as_str().to_string()));
        clauses.push(format!("e.kind = ?{idx}"));
    }

    if let Some(ref tag) = parsed.tag {
        let idx = params.len() + 1;
        params.push(SqlValue::Text(tag.trim().to_string()));
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM json_each(e.tags_json) je WHERE lower(je.value) = lower(?{idx}))"
        ));
    }

    if parsed.due_only {
        let idx = params.len() + 1;
        params.push(SqlValue::Integer(now));
        clauses.push(has_due_card_sql("e.id", idx));
    }

    if parsed.pinned_only {
        clauses.push("e.pinned = 1".to_string());
    }

    let mastery = live_mastery_sql("e", now);
    match parsed.mastery_band {
        Some(MasteryBand::Low) => {
            clauses.push(format!("{mastery} < 0.4"));
        }
        Some(MasteryBand::Medium) => {
            clauses.push(format!("({mastery} >= 0.4 AND {mastery} < 0.75)"));
        }
        Some(MasteryBand::High) => {
            clauses.push(format!("{mastery} >= 0.75"));
        }
        None => {
            if let Some(max_m) = parsed.max_mastery {
                let idx = params.len() + 1;
                params.push(SqlValue::Real(max_m));
                clauses.push(format!("{mastery} <= ?{idx}"));
            }
        }
    }
}

fn has_explainer_only_facets(parsed: &ParsedSearchQuery) -> bool {
    parsed.topic.is_some()
        || parsed.kind.is_some()
        || parsed.tag.is_some()
        || parsed.due_only
        || parsed.pinned_only
        || parsed.mastery_band.is_some()
        || parsed.max_mastery.is_some()
}

impl DidactumDb {
    /// Performs faceted FTS5 search across explainers, flashcards, messages, and attachments
    /// according to `query.scope`.
    pub fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, DbError> {
        let parsed = parse_search_query(query);
        let now = now_secs();

        self.read(|conn| {
            let mut hits = Vec::new();
            match parsed.scope {
                SearchScope::Explainers => {
                    search_explainers(conn, &parsed, now, &mut hits)?;
                }
                SearchScope::Flashcards => {
                    search_flashcards(conn, &parsed, now, &mut hits)?;
                }
                SearchScope::Messages => {
                    search_messages(conn, &parsed, &mut hits)?;
                }
                SearchScope::Attachments => {
                    search_attachments(conn, &parsed, &mut hits)?;
                }
                SearchScope::All => {
                    search_explainers(conn, &parsed, now, &mut hits)?;
                    search_flashcards(conn, &parsed, now, &mut hits)?;
                    if !has_explainer_only_facets(&parsed) && parsed.has_text() {
                        search_messages(conn, &parsed, &mut hits)?;
                        search_attachments(conn, &parsed, &mut hits)?;
                    }
                }
            }

            hits.sort_by(|a, b| {
                a.rank
                    .partial_cmp(&b.rank)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            hits.truncate(parsed.limit);
            Ok(hits)
        })
    }
}

/// The most chats [`DidactumDb::search_conversations`] returns.
const MAX_CONVERSATION_MATCHES: usize = 10;
const SNIPPET_CHARS: usize = 200;

/// Plain text around the first query word found in `content`, else its opening.
fn chat_snippet(content: &str, terms: &[String]) -> String {
    let text = chat_plain_text(content);
    // ASCII-only folding keeps byte offsets valid for slicing `text`.
    let folded = text.to_ascii_lowercase();
    let hit = terms
        .iter()
        .filter_map(|t| folded.find(&t.to_ascii_lowercase()))
        .min()
        .unwrap_or(0);
    let from = text[..hit].chars().count().saturating_sub(SNIPPET_CHARS / 4);
    let mut snippet: String = text.chars().skip(from).take(SNIPPET_CHARS).collect();
    if from > 0 {
        snippet.insert(0, '…');
    }
    if text.chars().count() > from + SNIPPET_CHARS {
        snippet.push('…');
    }
    snippet
}

impl DidactumDb {
    /// Past chats matching `query`, or linked to `explainer_id`, or both: one row per chat.
    /// With only an artifact, the chat that made it comes first.
    pub fn search_conversations(
        &self,
        query: Option<&str>,
        explainer_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ConversationMatch>, DbError> {
        let limit = limit.clamp(1, MAX_CONVERSATION_MATCHES);
        let terms = tokenize_raw_query(query.unwrap_or_default());
        let (substring_terms, fts_tokens): (Vec<String>, Vec<String>) =
            terms.iter().cloned().partition(|t| needs_substring_match(t));
        let fts_match = build_fts_match(&fts_tokens);
        let has_text = fts_match.is_some() || !substring_terms.is_empty();
        // Words were asked for but none is searchable: that matches nothing, not everything.
        let asked = query.is_some_and(|q| !q.trim().is_empty());
        if !has_text && (asked || explainer_id.is_none()) {
            return Ok(Vec::new());
        }

        self.read(|conn| {
            let explainer = explainer_id
                .map(|id| resolve_explainer_id(conn, id))
                .transpose()?;
            let mut params: Vec<SqlValue> = Vec::new();
            let sql = if has_text {
                let mut clauses = vec![
                    "c.deleted_at IS NULL".to_string(),
                    "m.role IN ('user', 'assistant')".to_string(),
                ];
                let mut order = "m.created_at DESC";
                if let Some(fts) = fts_match {
                    params.push(SqlValue::Text(fts));
                    clauses.push("messages_fts MATCH ?1".to_string());
                    order = "bm25(messages_fts, 0.0, 0.0, 1.0), m.created_at DESC";
                }
                clauses.extend(substring_clause(
                    &["messages_fts.content"],
                    &substring_terms,
                    &mut params,
                ));
                if let Some(id) = explainer {
                    params.push(SqlValue::Text(id));
                    clauses.push(format!(
                        "EXISTS (SELECT 1 FROM conversation_trail t
                         WHERE t.conversation_id = c.id AND t.explainer_id = ?{})",
                        params.len()
                    ));
                }
                format!(
                    "SELECT c.id, c.title, c.updated_at, m.id, m.content
                     FROM messages_fts
                     JOIN messages m ON m.id = messages_fts.message_id
                     JOIN conversations c ON c.id = m.conversation_id
                     WHERE {}
                     ORDER BY {order}
                     LIMIT 200",
                    clauses.join(" AND ")
                )
            } else {
                params.push(SqlValue::Text(explainer.unwrap_or_default()));
                "SELECT c.id, c.title, c.updated_at, m.id, m.content
                 FROM conversation_trail t
                 JOIN conversations c ON c.id = t.conversation_id
                 LEFT JOIN messages m ON m.id = t.message_id AND m.conversation_id = c.id
                 WHERE t.explainer_id = ?1 AND c.deleted_at IS NULL
                 ORDER BY (t.origin = 'made') DESC, t.created_at ASC, t.rowid ASC"
                    .to_string()
            };

            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(params.iter()))?;
            let mut found: Vec<ConversationMatch> = Vec::new();
            while let Some(row) = rows.next()? {
                if found.len() == limit {
                    break;
                }
                let conversation_id: String = row.get(0)?;
                if found.iter().any(|m| m.conversation_id == conversation_id) {
                    continue;
                }
                let content: Option<String> = row.get(4)?;
                let mut linked_explainers = Vec::new();
                for (_, artifact) in trail_artifacts(conn, &conversation_id)? {
                    if linked_explainers.len() < 6 && !linked_explainers.contains(&artifact) {
                        linked_explainers.push(artifact);
                    }
                }
                found.push(ConversationMatch {
                    conversation_id,
                    title: row.get(1)?,
                    updated_at: row.get(2)?,
                    message_id: row.get(3)?,
                    snippet: chat_snippet(content.as_deref().unwrap_or_default(), &terms),
                    linked_explainers,
                });
            }
            Ok(found)
        })
    }
}

fn search_explainers(
    conn: &Connection,
    parsed: &ParsedSearchQuery,
    now: i64,
    out: &mut Vec<SearchHit>,
) -> Result<(), DbError> {
    let mut clauses = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();

    let (from_join, snippet_expr, rank_expr) = if let Some(ref fts) = parsed.fts_match {
        params.push(SqlValue::Text(fts.clone()));
        clauses.push("explainer_fts MATCH ?1".to_string());
        (
            "FROM explainer_fts
             JOIN explainers e ON e.id = explainer_fts.explainer_id
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id",
            "snippet(explainer_fts, -1, '<mark>', '</mark>', '…', 24)",
            "bm25(explainer_fts, 0.0, 10.0, 5.0, 4.0, 3.0, 3.0, 1.0)",
        )
    } else if !parsed.substring_terms.is_empty() {
        (
            "FROM explainer_fts
             JOIN explainers e ON e.id = explainer_fts.explainer_id
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id",
            "e.summary",
            "0.0",
        )
    } else {
        (
            "FROM explainers e
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id",
            "e.summary",
            "0.0",
        )
    };

    append_explainer_substring(parsed, &mut clauses, &mut params);
    append_explainer_filters(parsed, now, &mut clauses, &mut params);

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let limit_idx = params.len() + 1;
    params.push(SqlValue::Integer(parsed.limit as i64));

    let mastery = live_mastery_sql("e", now);
    let sql = format!(
        "SELECT e.id, e.slug, e.title, {snippet_expr} AS snip,
                s.name, t.name, e.kind, e.tags_json, {mastery} AS mastery, {rank_expr} AS rank
         {from_join}
         {where_sql}
         ORDER BY rank ASC, e.pinned DESC, e.updated_at DESC
         LIMIT ?{limit_idx}"
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        let id: String = row.get(0)?;
        let kind_str: String = row.get(6)?;
        let tags_json: String = row.get(7)?;
        Ok(SearchHit {
            hit_type: "explainer".to_string(),
            id: id.clone(),
            explainer_id: Some(id),
            conversation_id: None,
            slug: Some(row.get(1)?),
            title: row.get(2)?,
            snippet: row.get(3)?,
            subject_name: row.get(4)?,
            topic_name: row.get(5)?,
            kind: ExplainerKind::parse(&kind_str),
            tags: serde_json::from_str(&tags_json).unwrap_or_default(),
            mastery_score: Some(row.get(8)?),
            rank: row.get(9)?,
        })
    })?;

    for row in rows {
        out.push(row?);
    }
    Ok(())
}

fn search_flashcards(
    conn: &Connection,
    parsed: &ParsedSearchQuery,
    now: i64,
    out: &mut Vec<SearchHit>,
) -> Result<(), DbError> {
    let mut clauses = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();

    let (from_join, snippet_expr, rank_expr) = if let Some(ref fts) = parsed.fts_match {
        params.push(SqlValue::Text(fts.clone()));
        clauses.push("flashcards_fts MATCH ?1".to_string());
        (
            "FROM flashcards_fts
             JOIN flashcards fc ON fc.id = flashcards_fts.flashcard_id
             JOIN explainers e ON e.id = fc.explainer_id
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id",
            "snippet(flashcards_fts, -1, '<mark>', '</mark>', '…', 24)",
            "bm25(flashcards_fts, 0.0, 0.0, 5.0, 3.0, 2.0)",
        )
    } else if !parsed.substring_terms.is_empty() {
        (
            "FROM flashcards_fts
             JOIN flashcards fc ON fc.id = flashcards_fts.flashcard_id
             JOIN explainers e ON e.id = fc.explainer_id
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id",
            "fc.back",
            "0.0",
        )
    } else if matches!(parsed.scope, SearchScope::Flashcards) {
        (
            "FROM flashcards fc
             JOIN explainers e ON e.id = fc.explainer_id
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id",
            "fc.back",
            "0.0",
        )
    } else {
        // Under SearchScope::All without free text, avoid duplicating explainer hits with flashcards.
        return Ok(());
    };

    clauses.extend(substring_clause(
        &["flashcards_fts.front", "flashcards_fts.back", "flashcards_fts.hint"],
        &parsed.substring_terms,
        &mut params,
    ));
    append_explainer_filters(parsed, now, &mut clauses, &mut params);
    if parsed.due_only {
        let idx = params.len() + 1;
        params.push(SqlValue::Integer(now));
        clauses.push(due_sql("fc", idx));
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let limit_idx = params.len() + 1;
    params.push(SqlValue::Integer(parsed.limit as i64));

    let mastery = live_mastery_sql("e", now);
    let sql = format!(
        "SELECT fc.id, fc.explainer_id, e.slug, fc.front, {snippet_expr} AS snip,
                s.name, t.name, e.kind, e.tags_json, {mastery} AS mastery, {rank_expr} AS rank
         {from_join}
         {where_sql}
         ORDER BY rank ASC, fc.due_at ASC
         LIMIT ?{limit_idx}"
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        let kind_str: String = row.get(7)?;
        let tags_json: String = row.get(8)?;
        Ok(SearchHit {
            hit_type: "flashcard".to_string(),
            id: row.get(0)?,
            explainer_id: Some(row.get(1)?),
            conversation_id: None,
            slug: Some(row.get(2)?),
            title: row.get(3)?,
            snippet: row.get(4)?,
            subject_name: row.get(5)?,
            topic_name: row.get(6)?,
            kind: ExplainerKind::parse(&kind_str),
            tags: serde_json::from_str(&tags_json).unwrap_or_default(),
            mastery_score: Some(row.get(9)?),
            rank: row.get(10)?,
        })
    })?;

    for row in rows {
        out.push(row?);
    }
    Ok(())
}

fn search_messages(
    conn: &Connection,
    parsed: &ParsedSearchQuery,
    out: &mut Vec<SearchHit>,
) -> Result<(), DbError> {
    let mut clauses = vec!["c.deleted_at IS NULL".to_string()];
    let mut params: Vec<SqlValue> = Vec::new();

    let (from_join, snippet_expr, rank_expr) = if let Some(ref fts) = parsed.fts_match {
        params.push(SqlValue::Text(fts.clone()));
        clauses.push("messages_fts MATCH ?1".to_string());
        (
            "FROM messages_fts
             JOIN messages m ON m.id = messages_fts.message_id
             JOIN conversations c ON c.id = m.conversation_id
             LEFT JOIN subjects s ON s.id = c.subject_id",
            "snippet(messages_fts, -1, '<mark>', '</mark>', '…', 24)",
            "bm25(messages_fts, 0.0, 0.0, 1.0)",
        )
    } else if !parsed.substring_terms.is_empty() {
        (
            "FROM messages_fts
             JOIN messages m ON m.id = messages_fts.message_id
             JOIN conversations c ON c.id = m.conversation_id
             LEFT JOIN subjects s ON s.id = c.subject_id",
            "substr(m.content, 1, 200)",
            "0.0",
        )
    } else {
        (
            "FROM messages m
             JOIN conversations c ON c.id = m.conversation_id
             LEFT JOIN subjects s ON s.id = c.subject_id",
            "substr(m.content, 1, 200)",
            "0.0",
        )
    };

    clauses.extend(substring_clause(
        &["messages_fts.content"],
        &parsed.substring_terms,
        &mut params,
    ));
    if let Some(ref sub) = parsed.subject {
        let trimmed = sub.trim();
        let slug = slugify(trimmed);
        let idx1 = params.len() + 1;
        params.push(SqlValue::Text(trimmed.to_string()));
        let idx2 = params.len() + 1;
        params.push(SqlValue::Text(slug));
        clauses.push(format!(
            "(s.id = ?{idx1} OR lower(s.name) = lower(?{idx1}) OR s.slug = ?{idx2})"
        ));
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let limit_idx = params.len() + 1;
    params.push(SqlValue::Integer(parsed.limit as i64));

    let sql = format!(
        "SELECT m.id, m.conversation_id, c.active_explainer_id, c.title,
                {snippet_expr} AS snip, s.name, {rank_expr} AS rank
         {from_join}
         {where_sql}
         ORDER BY rank ASC, m.created_at DESC
         LIMIT ?{limit_idx}"
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(SearchHit {
            hit_type: "message".to_string(),
            id: row.get(0)?,
            explainer_id: row.get(2)?,
            conversation_id: Some(row.get(1)?),
            slug: None,
            title: row.get(3)?,
            snippet: row.get(4)?,
            subject_name: row.get(5)?,
            topic_name: None,
            kind: None,
            tags: Vec::new(),
            mastery_score: None,
            rank: row.get(6)?,
        })
    })?;

    for row in rows {
        out.push(row?);
    }
    Ok(())
}

fn search_attachments(
    conn: &Connection,
    parsed: &ParsedSearchQuery,
    out: &mut Vec<SearchHit>,
) -> Result<(), DbError> {
    let mut clauses = vec!["(c.id IS NULL OR c.deleted_at IS NULL)".to_string()];
    let mut params: Vec<SqlValue> = Vec::new();

    let (from_join, snippet_expr, rank_expr) = if let Some(ref fts) = parsed.fts_match {
        params.push(SqlValue::Text(fts.clone()));
        clauses.push("attachments_fts MATCH ?1".to_string());
        (
            "FROM attachments_fts
             JOIN attachments a ON a.id = attachments_fts.attachment_id
             LEFT JOIN conversations c ON c.id = a.conversation_id
             LEFT JOIN subjects s ON s.id = c.subject_id",
            "snippet(attachments_fts, -1, '<mark>', '</mark>', '…', 24)",
            "bm25(attachments_fts, 0.0, 0.0, 4.0, 1.0)",
        )
    } else if !parsed.substring_terms.is_empty() {
        (
            "FROM attachments_fts
             JOIN attachments a ON a.id = attachments_fts.attachment_id
             LEFT JOIN conversations c ON c.id = a.conversation_id
             LEFT JOIN subjects s ON s.id = c.subject_id",
            "COALESCE(substr(a.extracted_text, 1, 200), a.filename)",
            "0.0",
        )
    } else {
        (
            "FROM attachments a
             LEFT JOIN conversations c ON c.id = a.conversation_id
             LEFT JOIN subjects s ON s.id = c.subject_id",
            "COALESCE(substr(a.extracted_text, 1, 200), a.filename)",
            "0.0",
        )
    };

    clauses.extend(substring_clause(
        &["attachments_fts.filename", "attachments_fts.extracted_text"],
        &parsed.substring_terms,
        &mut params,
    ));
    if let Some(ref sub) = parsed.subject {
        let trimmed = sub.trim();
        let slug = slugify(trimmed);
        let idx1 = params.len() + 1;
        params.push(SqlValue::Text(trimmed.to_string()));
        let idx2 = params.len() + 1;
        params.push(SqlValue::Text(slug));
        clauses.push(format!(
            "(s.id = ?{idx1} OR lower(s.name) = lower(?{idx1}) OR s.slug = ?{idx2})"
        ));
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let limit_idx = params.len() + 1;
    params.push(SqlValue::Integer(parsed.limit as i64));

    let sql = format!(
        "SELECT a.id, a.conversation_id, c.active_explainer_id, a.filename,
                {snippet_expr} AS snip, s.name, {rank_expr} AS rank
         {from_join}
         {where_sql}
         ORDER BY rank ASC, a.created_at DESC
         LIMIT ?{limit_idx}"
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(SearchHit {
            hit_type: "attachment".to_string(),
            id: row.get(0)?,
            explainer_id: row.get(2)?,
            conversation_id: row.get(1)?,
            slug: None,
            title: row.get(3)?,
            snippet: row.get(4)?,
            subject_name: row.get(5)?,
            topic_name: None,
            kind: None,
            tags: Vec::new(),
            mastery_score: None,
            rank: row.get(6)?,
        })
    })?;

    for row in rows {
        out.push(row?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CreateExplainerInput;

    #[test]
    fn thai_unspaced_script_matches_as_substring() {
        let db = DidactumDb::open_in_memory().expect("in-memory db");
        let exp = db
            .create_explainer(CreateExplainerInput {
                title: "การตลาดและการเงิน".to_string(),
                html_body: "<p>การวางแผนการตลาด</p>".to_string(),
                ..Default::default()
            })
            .expect("create explainer");

        let hits = db
            .search(&SearchQuery {
                q: "ตลาด".to_string(),
                scope: Some(SearchScope::Explainers),
                ..Default::default()
            })
            .expect("thai substring search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, exp.summary.id);
    }
}
