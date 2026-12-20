//! Canonical syllabi: the subject and unit names lessons must be filed under.
//!
//! A syllabus lives in `syllabi` + `syllabus_nodes`, never in the library's `subjects`/`topics`:
//! the library shows only what holds lessons. The built-in Standard Syllabus is seeded once; a
//! school syllabus can be imported from pasted text or a file and made active instead.
//!
//! Everything here is deterministic and offline: alias matching, the prompt-echo check, the
//! outline parser and the keyword reclassifier run without a model.

use std::collections::{HashMap, HashSet};

use protocol::validation::{clip_text, collapse_whitespace, has_unspaced_script, normalized_words};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::{
    new_id, now_secs, resolve_or_create_subject, resolve_or_create_topic, resolve_subject_id,
    resolve_topic_id, sync_explainer_fts, DidactumDb,
};
use crate::error::DbError;
use crate::recall::{due_cards_sql, live_mastery_sql, retrievability};
use crate::sm2::SECONDS_PER_DAY;

pub const STANDARD_SYLLABUS_NAME: &str = "Standard Syllabus";
const STANDARD_PACK: &str = include_str!("../syllabus/standard.txt");

/// Settings key holding the last reclassification, so it can be undone.
pub const SETTING_RECLASSIFY_UNDO: &str = "syllabus_reclassify_undo";

const MAX_SUBJECTS: usize = 40;
const MAX_TOPICS_PER_SUBJECT: usize = 60;
const MAX_ALIASES: usize = 16;
const MAX_NAME_CHARS: usize = 80;
/// Longest syllabus text the parser reads; a syllabus is an outline, not a textbook.
pub const MAX_SYLLABUS_TEXT_BYTES: usize = 256 * 1024;

/// Subjects that mean "not filed yet": their lessons are fair game for the reclassifier.
const GENERIC_SUBJECTS: &[&str] = &[
    "general", "uncategorized", "uncategorised", "unfiled", "misc", "miscellaneous", "other", "inbox",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyllabusTopic {
    pub name: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyllabusSubject {
    pub name: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub topics: Vec<SyllabusTopic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Syllabus {
    pub id: String,
    pub name: String,
    pub is_active: bool,
    pub is_builtin: bool,
    pub created_at: i64,
    #[serde(default)]
    pub target_date: Option<i64>,
    pub subjects: Vec<SyllabusSubject>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyllabusSummary {
    pub id: String,
    pub name: String,
    pub is_active: bool,
    pub is_builtin: bool,
    pub created_at: i64,
    #[serde(default)]
    pub target_date: Option<i64>,
    pub subject_count: i64,
    pub topic_count: i64,
}

/// Deterministic exam-horizon readiness for the active syllabus when `target_date` is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExamReadiness {
    pub target_date: i64,
    pub days_remaining: i64,
    pub readiness_pct: i64,
    pub coverage_pct: i64,
    pub recall_pct: i64,
    pub due_before_exam: i64,
    pub pulled_forward: i64,
    pub sprint_count: i64,
    pub open_traps: i64,
    pub uncovered_units: i64,
    pub daily_target: i64,
}

/// How much of one syllabus unit (or subject) the learner's library holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageUnit {
    pub name: String,
    pub lesson_count: i64,
    pub avg_mastery: f64,
    pub due_cards: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageSubject {
    pub name: String,
    pub lesson_count: i64,
    pub avg_mastery: f64,
    pub due_cards: i64,
    pub units: Vec<CoverageUnit>,
    /// Names of units with no lesson yet.
    pub uncovered: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyllabusCoverage {
    pub syllabus_id: String,
    pub syllabus_name: String,
    pub unit_count: i64,
    pub covered_count: i64,
    #[serde(default)]
    pub target_date: Option<i64>,
    #[serde(default)]
    pub readiness: Option<ExamReadiness>,
    pub subjects: Vec<CoverageSubject>,
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap_year(year) { 29 } else { 28 },
        _ => 0,
    }
}

/// Howard Hinnant's civil-from-days / days-from-civil (UTC, 1970-01-01 = 0).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

/// Parses `""` -> `None`, a `YYYY-MM-DD` calendar date -> end of that UTC day (`23:59:59Z`),
/// or a positive Unix timestamp in seconds. Rejects malformed dates.
pub fn parse_target_date(raw: &str) -> Result<Option<i64>, DbError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let ts: i64 = trimmed
            .parse()
            .map_err(|_| DbError::InvalidInput("target date timestamp is out of range".to_string()))?;
        if ts <= 0 {
            return Err(DbError::InvalidInput("target date must be a valid future or current date".to_string()));
        }
        return Ok(Some(ts));
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 3
        || parts[0].len() != 4
        || parts[1].len() != 2
        || parts[2].len() != 2
    {
        return Err(DbError::InvalidInput(
            "exam target date must use YYYY-MM-DD format".to_string(),
        ));
    }
    let year: i64 = parts[0]
        .parse()
        .map_err(|_| DbError::InvalidInput("invalid year in exam target date".to_string()))?;
    let month: i64 = parts[1]
        .parse()
        .map_err(|_| DbError::InvalidInput("invalid month in exam target date".to_string()))?;
    let day: i64 = parts[2]
        .parse()
        .map_err(|_| DbError::InvalidInput("invalid day in exam target date".to_string()))?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
        return Err(DbError::InvalidInput(format!("invalid calendar date '{trimmed}'")));
    }
    let end_of_day = days_from_civil(year, month, day) * SECONDS_PER_DAY + (SECONDS_PER_DAY - 1);
    Ok(Some(end_of_day))
}

/// Formats Unix seconds as a UTC `YYYY-MM-DD` date string.
pub fn format_target_date(ts: i64) -> String {
    let (year, month, day) = civil_from_days(ts.div_euclid(SECONDS_PER_DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

#[derive(Default)]
struct Tally {
    lessons: i64,
    mastery: f64,
    due: i64,
}

impl Tally {
    fn add(&mut self, mastery: f64, due: i64) {
        self.lessons += 1;
        self.mastery += mastery;
        self.due += due;
    }
    fn avg(&self) -> f64 {
        if self.lessons == 0 { 0.0 } else { self.mastery / self.lessons as f64 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReclassifiedExplainer {
    pub explainer_id: String,
    pub title: String,
    pub subject_name: String,
    pub topic_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReclassifyReport {
    /// Present when something moved: pass it to undo.
    pub batch_id: Option<String>,
    pub moved: Vec<ReclassifiedExplainer>,
    /// Unfiled lessons no syllabus unit clearly matched; they stay where they were.
    pub unmatched: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoveRecord {
    explainer_id: String,
    subject_id: Option<String>,
    topic_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TopicRow {
    id: String,
    slug: String,
    name: String,
    sort_order: i64,
    created_at: i64,
    updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubjectRow {
    id: String,
    slug: String,
    name: String,
    color: String,
    icon: String,
    sort_order: i64,
    created_at: i64,
    updated_at: i64,
    topics: Vec<TopicRow>,
}

/// Everything undo needs: where each lesson was, what the run created, and the emptied
/// placeholder subjects ("General", prompt-echo folders) it removed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReclassifySnapshot {
    batch_id: String,
    moves: Vec<MoveRecord>,
    created_subject_ids: Vec<String>,
    created_topic_ids: Vec<String>,
    removed_subjects: Vec<SubjectRow>,
}

/* ---------------- matching ---------------- */

/// Lowercased words with punctuation dropped. An apostrophe joins (`newton's` -> `newtons`);
/// `&` and `and` are not words, so `Optics & Waves` and `optics and waves` agree.
fn match_tokens(raw: &str) -> Vec<String> {
    normalized_words(raw)
        .into_iter()
        .filter(|t| t != "and")
        .collect()
}

/// The comparison form of a name: equal keys mean "the same category".
pub fn match_key(raw: &str) -> String {
    match_tokens(raw).join(" ")
}

/// Text prepared once for many term lookups.
struct Haystack {
    padded: String,
}

impl Haystack {
    fn new(text: &str) -> Self {
        Self {
            padded: format!(" {} ", match_key(text)),
        }
    }

    fn contains(&self, term_key: &str) -> bool {
        if term_key.is_empty() {
            return false;
        }
        if has_unspaced_script(term_key) {
            self.padded.contains(term_key)
        } else {
            self.padded.contains(&format!(" {term_key} "))
        }
    }
}

const QUESTION_OPENERS: &[&str] = &[
    "why", "how", "what", "whats", "when", "where", "who", "whom", "whose", "which", "explain",
    "help", "can", "could", "would", "should", "please", "tell", "teach", "describe", "give",
    "show", "make", "create", "i", "im", "ive",
];
const ECHO_PHRASES: &[&str] = &["how to", "help with", "help me", "can you", "i need", "i want"];
const ECHO_WORDS: &[&str] = &["my", "me", "homework", "assignment", "pls", "plz"];

/// Whether a would-be category is really the learner's request: a question, a sentence, a
/// first-person ask. Syllabus names never look like this; `"Why is the sky blue"` does.
pub fn looks_like_prompt_echo(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains(['?', '？', '؟']) || trimmed.chars().count() > 60 {
        return true;
    }
    let words: Vec<String> = trimmed
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase().replace(['\'', '’'], ""))
        .filter(|w| !w.is_empty() && w != "and")
        .collect();
    if words.len() > 5 {
        return true;
    }
    if words.first().is_some_and(|w| QUESTION_OPENERS.contains(&w.as_str())) {
        return true;
    }
    if words.iter().any(|w| ECHO_WORDS.contains(&w.as_str()) || w.starts_with("explain")) {
        return true;
    }
    let joined = format!(" {} ", words.join(" "));
    ECHO_PHRASES.iter().any(|p| joined.contains(&format!(" {p} ")))
}

fn is_generic_subject(name: &str) -> bool {
    GENERIC_SUBJECTS.contains(&match_key(name).as_str())
}

fn names_match(key: &str, name: &str, code: &str, aliases: &[String]) -> bool {
    !key.is_empty()
        && (match_key(name) == key
            || (!code.is_empty() && match_key(code) == key)
            || aliases.iter().any(|a| match_key(a) == key))
}

impl Syllabus {
    /// The subject this name, code or alias denotes (`"AP Bio"` -> Biology).
    pub fn find_subject(&self, raw: &str) -> Option<&SyllabusSubject> {
        let key = match_key(raw);
        self.subjects
            .iter()
            .find(|s| names_match(&key, &s.name, &s.code, &s.aliases))
    }

    /// The unit of `subject` this name, code or keyword denotes.
    pub fn find_topic<'a>(&self, subject: &'a SyllabusSubject, raw: &str) -> Option<&'a SyllabusTopic> {
        let key = match_key(raw);
        subject
            .topics
            .iter()
            .find(|t| names_match(&key, &t.name, &t.code, &t.aliases))
    }

    /// The one unit, in any subject, this name denotes; `None` when absent or ambiguous.
    pub fn find_topic_anywhere(&self, raw: &str) -> Option<(&SyllabusSubject, &SyllabusTopic)> {
        let mut found = self
            .subjects
            .iter()
            .filter_map(|s| self.find_topic(s, raw).map(|t| (s, t)));
        let first = found.next()?;
        if found.any(|(s, _)| s.name != first.0.name) {
            return None;
        }
        Some(first)
    }

    pub fn subject_names(&self) -> Vec<&str> {
        self.subjects.iter().map(|s| s.name.as_str()).collect()
    }
}

/* ---------------- the built-in pack ---------------- */

fn split_terms(list: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    list.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .filter(|t| seen.insert(match_key(t)))
        .map(str::to_string)
        .collect()
}

/// The Standard Syllabus: 15 disciplines with their units, AP/IB shorthands and names in the
/// languages learners use most.
pub fn standard_syllabus() -> Vec<SyllabusSubject> {
    let mut subjects: Vec<SyllabusSubject> = Vec::new();
    for line in STANDARD_PACK.lines().map(str::trim) {
        let (marker, rest) = match line.chars().next() {
            Some(m @ ('=' | '-')) => (m, line[1..].trim()),
            _ => continue,
        };
        let (name, aliases) = rest.split_once('|').unwrap_or((rest, ""));
        let name = name.trim().to_string();
        let aliases = split_terms(aliases);
        if marker == '=' {
            subjects.push(SyllabusSubject { name, code: String::new(), aliases, topics: Vec::new() });
        } else if let Some(subject) = subjects.last_mut() {
            subject.topics.push(SyllabusTopic { name, code: String::new(), aliases });
        }
    }
    subjects
}

/* ---------------- the outline parser ---------------- */

const UNIT_WORDS: &[&str] = &[
    "unit", "chapter", "ch", "module", "topic", "week", "part", "section", "lesson", "theme",
    "unidad", "capítulo", "capitulo", "tema", "chapitre", "unité", "unite", "kapitel", "einheit",
    "unità", "capitolo", "módulo", "modulo",
];

/// Section headings that describe the course rather than teach it.
const ADMIN_HEADINGS: &[&str] = &[
    "course description", "description", "overview", "introduction", "grading", "grades",
    "grading policy", "materials", "required materials", "textbook", "textbooks", "policies",
    "classroom policies", "attendance", "contact", "contact information", "office hours",
    "schedule", "calendar", "assessment", "assessments", "course objectives", "objectives",
    "learning outcomes", "outcomes", "prerequisites", "late work", "academic integrity",
    "resources", "welcome", "about", "expectations", "supplies", "evaluation",
];

const TITLE_NOISE: &[&str] = &[
    "syllabus", "course outline", "curriculum", "outline", "course", "scheme of work", "plan",
];

enum OutlineLine {
    Heading { level: usize, text: String },
    Unit { code: String, text: String },
    Numbered { indent: usize, text: String },
    Bullet { text: String },
    Plain(String),
}

fn clip(text: &str) -> String {
    let collapsed = collapse_whitespace(text);
    let trimmed = collapsed.trim_matches(|c: char| matches!(c, ':' | '-' | '–' | '.') || c.is_whitespace());
    clip_text(trimmed, MAX_NAME_CHARS)
}

fn is_number_like(token: &str) -> bool {
    let t = token.trim_end_matches(['.', ':', ')', '-', '–']);
    !t.is_empty()
        && (t.chars().all(|c| c.is_ascii_digit() || c == '.')
            || (t.len() <= 4 && t.chars().all(|c| matches!(c.to_ascii_lowercase(), 'i' | 'v' | 'x' | 'l')))
            || (t.len() == 1 && t.chars().all(|c| c.is_ascii_alphabetic())))
}

/// `Unit 1: Cells`, `Chapter 2 - Atoms`, `Week 3. Waves` -> (code, title).
fn parse_unit(line: &str) -> Option<(String, String)> {
    let mut parts = line.splitn(3, char::is_whitespace);
    let word = parts.next()?.trim_end_matches(['.', ':']);
    if !UNIT_WORDS.contains(&word.to_lowercase().as_str()) {
        return None;
    }
    let number = parts.next()?;
    if !is_number_like(number) {
        return None;
    }
    let code = format!("{word} {}", number.trim_end_matches(['.', ':', ')', '-', '–']));
    let title = clip(parts.next().unwrap_or(""));
    Some((code.clone(), if title.is_empty() { code } else { title }))
}

/// `1. Cells`, `2) Atoms`, `3.1 Waves` -> title.
fn parse_numbered(line: &str) -> Option<String> {
    let (number, rest) = line.split_once(char::is_whitespace)?;
    let ends_like_list = number.ends_with('.') || number.ends_with(')') || number.contains('.');
    if !ends_like_list || !number.trim_end_matches(['.', ')']).chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let title = clip(rest);
    (!title.is_empty()).then_some(title)
}

fn classify(raw: &str) -> Option<OutlineLine> {
    let indent = raw.chars().take_while(|c| c.is_whitespace()).count();
    let line = raw.trim();
    // Empty lines, and the page separators PDF extraction inserts.
    if line.is_empty() || (line.starts_with("--- Page ") && line.ends_with("---")) {
        return None;
    }
    if let Some(stripped) = line.strip_prefix('#') {
        let level = 1 + stripped.chars().take_while(|c| *c == '#').count();
        let text = clip(stripped.trim_start_matches('#'));
        if text.is_empty() {
            return None;
        }
        return Some(match parse_unit(&text) {
            Some((code, text)) => OutlineLine::Unit { code, text },
            None => OutlineLine::Heading { level, text },
        });
    }
    for marker in ["- ", "* ", "+ ", "• ", "– ", "◦ ", "▪ ", "· "] {
        if let Some(rest) = line.strip_prefix(marker) {
            let rest = ["[ ] ", "[x] ", "[X] "].iter().find_map(|b| rest.strip_prefix(b)).unwrap_or(rest);
            let text = clip(rest);
            if let Some((code, unit)) = parse_unit(&text) {
                return Some(OutlineLine::Unit { code, text: unit });
            }
            return (!text.is_empty()).then_some(OutlineLine::Bullet { text });
        }
    }
    if let Some((code, text)) = parse_unit(line) {
        return Some(OutlineLine::Unit { code, text });
    }
    if let Some(text) = parse_numbered(line) {
        return Some(OutlineLine::Numbered { indent, text });
    }
    Some(OutlineLine::Plain(clip(line)))
}

fn is_admin_heading(text: &str) -> bool {
    let key = match_key(text);
    ADMIN_HEADINGS.iter().any(|a| key == *a || key.starts_with(&format!("{a} ")))
}

/// `AP Biology Syllabus 2025-2026` -> `AP Biology`.
fn clean_title(text: &str) -> String {
    let mut words: Vec<&str> = text
        .split_whitespace()
        .filter(|w| {
            let bare = w.trim_matches(|c: char| !c.is_alphanumeric());
            !(bare.len() >= 4 && bare.chars().take(4).all(|c| c.is_ascii_digit()))
        })
        .collect();
    let lower = |w: &str| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    loop {
        let before = words.len();
        for noise in TITLE_NOISE {
            let phrase: Vec<&str> = noise.split(' ').collect();
            let n = phrase.len();
            if words.len() > n && words[words.len() - n..].iter().map(|w| lower(w)).eq(phrase.iter().map(|p| p.to_string())) {
                words.truncate(words.len() - n);
            }
            if words.len() > n && words[..n].iter().map(|w| lower(w)).eq(phrase.iter().map(|p| p.to_string())) {
                words.drain(..n);
            }
        }
        if words.len() == before {
            break;
        }
    }
    clip(&words.join(" "))
}

struct OutlineBuilder {
    subjects: Vec<SyllabusSubject>,
    fallback: String,
}

impl OutlineBuilder {
    fn subject(&mut self) -> &mut SyllabusSubject {
        if self.subjects.is_empty() {
            let fallback = self.fallback.clone();
            self.start_subject(&fallback);
        }
        self.subjects.last_mut().expect("a subject was just ensured")
    }

    fn start_subject(&mut self, name: &str) {
        let key = match_key(name);
        if let Some(pos) = self.subjects.iter().position(|s| match_key(&s.name) == key) {
            let existing = self.subjects.remove(pos);
            self.subjects.push(existing);
        } else if self.subjects.len() < MAX_SUBJECTS {
            self.subjects.push(SyllabusSubject {
                name: name.to_string(),
                code: String::new(),
                aliases: Vec::new(),
                topics: Vec::new(),
            });
        }
    }

    fn add_topic(&mut self, code: String, name: String) {
        let subject = self.subject();
        let key = match_key(&name);
        if key.is_empty()
            || subject.topics.len() >= MAX_TOPICS_PER_SUBJECT
            || subject.topics.iter().any(|t| match_key(&t.name) == key)
        {
            return;
        }
        subject.topics.push(SyllabusTopic { name, code, aliases: Vec::new() });
    }

    /// A detail line under a unit becomes one of its keywords.
    fn add_detail(&mut self, text: String) {
        let subject = self.subject();
        match subject.topics.last_mut() {
            Some(topic) => {
                if topic.aliases.len() < MAX_ALIASES && text.split_whitespace().count() <= 6 {
                    topic.aliases.push(text);
                }
            }
            None => self.add_topic(String::new(), text),
        }
    }
}

fn standard_reference() -> Syllabus {
    Syllabus {
        id: String::new(),
        name: STANDARD_SYLLABUS_NAME.to_string(),
        is_active: false,
        is_builtin: true,
        created_at: 0,
        target_date: None,
        subjects: standard_syllabus(),
    }
}

/// Reads a syllabus outline: Markdown headings, `Unit 1: ...` / `Chapter 2 - ...` lines,
/// numbered and bulleted lists. Several top-level headings make several subjects (so do
/// discipline headings under one document title); one heading or a title line names a single
/// subject, `fallback_subject` when there is neither. Units and top-level list items become
/// topics; lines under a unit become its keywords. Admin sections (grading, materials...) are
/// skipped. Offline and deterministic.
pub fn parse_syllabus_outline(text: &str, fallback_subject: &str) -> Vec<SyllabusSubject> {
    let text = if text.len() > MAX_SYLLABUS_TEXT_BYTES {
        let mut end = MAX_SYLLABUS_TEXT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    } else {
        text
    };
    let standard = standard_reference();
    let lines: Vec<OutlineLine> = text.lines().filter_map(classify).collect();
    let fallback = {
        let cleaned = clean_title(fallback_subject.rsplit_once('.').map_or(fallback_subject, |(stem, _)| stem));
        if cleaned.is_empty() { "My Syllabus".to_string() } else { cleaned }
    };

    let headings_at = |level: usize| -> Vec<&str> {
        lines
            .iter()
            .filter_map(|l| match l {
                OutlineLine::Heading { level: lv, text } if *lv == level && !is_admin_heading(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    };
    let mut levels: Vec<usize> = lines
        .iter()
        .filter_map(|l| match l {
            OutlineLine::Heading { level, text } if !is_admin_heading(text) => Some(*level),
            _ => None,
        })
        .collect();
    levels.sort_unstable();
    levels.dedup();
    let mut subject_level = levels.first().copied();
    let mut multi_subject = subject_level.is_some_and(|l| headings_at(l).len() >= 2);
    // `# Grade 9` over `## Mathematics`, `## Physics`: the top line is a title.
    if let (false, Some(&next)) = (multi_subject, levels.get(1)) {
        let disciplines = headings_at(next).iter().filter(|h| standard.find_subject(h).is_some()).count();
        if disciplines >= 2 {
            subject_level = Some(next);
            multi_subject = true;
        }
    }
    let has_units = lines.iter().any(|l| matches!(l, OutlineLine::Unit { .. }));
    let numbered_indent = lines
        .iter()
        .filter_map(|l| match l {
            OutlineLine::Numbered { indent, .. } => Some(*indent),
            _ => None,
        })
        .min();

    let mut builder = OutlineBuilder { subjects: Vec::new(), fallback };
    let mut skipping = false;
    let mut seen_content = false;
    // Whether list lines right now sit under a unit (and so describe it).
    let mut under_unit = false;
    for line in lines {
        match line {
            OutlineLine::Heading { level, text } => {
                skipping = is_admin_heading(&text);
                under_unit = false;
                seen_content = true;
                let Some(top) = subject_level else { continue };
                if skipping || level < top {
                    continue;
                }
                if level == top {
                    let name = clean_title(&text);
                    if !name.is_empty() && (multi_subject || builder.subjects.is_empty()) {
                        builder.start_subject(&name);
                    }
                } else {
                    builder.add_topic(String::new(), text);
                    under_unit = true;
                }
            }
            OutlineLine::Unit { code, text } => {
                skipping = false;
                builder.add_topic(code, text);
                under_unit = true;
                seen_content = true;
            }
            OutlineLine::Numbered { indent, text } => {
                seen_content = true;
                if skipping {
                    continue;
                }
                if !has_units && Some(indent) == numbered_indent {
                    builder.add_topic(String::new(), text);
                    under_unit = true;
                } else {
                    builder.add_detail(text);
                }
            }
            OutlineLine::Bullet { text } => {
                seen_content = true;
                if skipping {
                    continue;
                }
                if under_unit {
                    builder.add_detail(text);
                } else {
                    builder.add_topic(String::new(), text);
                }
            }
            OutlineLine::Plain(text) => {
                // A short first line with no heading anywhere is the document's title.
                if !seen_content && subject_level.is_none() && text.split_whitespace().count() <= 8 {
                    let name = clean_title(&text);
                    if !name.is_empty() {
                        builder.start_subject(&name);
                    }
                }
                seen_content = true;
            }
        }
    }

    let mut subjects = builder.subjects;
    // A school subject that is a standard discipline answers to the standard names too.
    for subject in &mut subjects {
        if let Some(canonical) = standard.find_subject(&subject.name) {
            let own = match_key(&subject.name);
            subject.aliases = std::iter::once(&canonical.name)
                .chain(&canonical.aliases)
                .filter(|a| match_key(a) != own)
                .cloned()
                .collect();
        }
    }
    subjects
}

/* ---------------- storage ---------------- */

/// Seeds the Standard Syllabus as the active syllabus when there is none.
pub(crate) fn seed_standard_syllabus(conn: &Connection) -> Result<(), DbError> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM syllabi", [], |r| r.get(0))?;
    if count == 0 {
        insert_syllabus(conn, STANDARD_SYLLABUS_NAME, true, true, &standard_syllabus(), now_secs())?;
    }
    Ok(())
}

fn insert_syllabus(
    conn: &Connection,
    name: &str,
    builtin: bool,
    active: bool,
    subjects: &[SyllabusSubject],
    now: i64,
) -> Result<String, DbError> {
    let id = new_id();
    if active {
        conn.execute("UPDATE syllabi SET is_active = 0 WHERE is_active = 1", [])?;
    }
    conn.execute(
        "INSERT INTO syllabi (id, name, is_active, is_builtin, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, name, i64::from(active), i64::from(builtin), now],
    )?;
    let mut stmt = conn.prepare(
        "INSERT INTO syllabus_nodes (id, syllabus_id, subject_name, topic_name, code, aliases_json, sort_order)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut order = 0_i64;
    for subject in subjects {
        stmt.execute(params![
            new_id(),
            id,
            subject.name,
            "",
            subject.code,
            serde_json::to_string(&subject.aliases)?,
            order
        ])?;
        order += 1;
        for topic in &subject.topics {
            stmt.execute(params![
                new_id(),
                id,
                subject.name,
                topic.name,
                topic.code,
                serde_json::to_string(&topic.aliases)?,
                order
            ])?;
            order += 1;
        }
    }
    Ok(id)
}

fn load_syllabus(conn: &Connection, id: &str) -> Result<Syllabus, DbError> {
    let (name, is_active, is_builtin, created_at, target_date): (String, i64, i64, i64, Option<i64>) = conn
        .query_row(
            "SELECT name, is_active, is_builtin, created_at, target_date FROM syllabi WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .ok_or_else(|| DbError::NotFound(format!("syllabus '{id}' not found")))?;

    let mut stmt = conn.prepare(
        "SELECT subject_name, topic_name, code, aliases_json FROM syllabus_nodes
         WHERE syllabus_id = ?1 ORDER BY sort_order ASC",
    )?;
    let rows = stmt.query_map(params![id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })?;
    let mut subjects: Vec<SyllabusSubject> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let (subject_name, topic_name, code, aliases_json) = row?;
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        let at = *index.entry(subject_name.clone()).or_insert_with(|| {
            subjects.push(SyllabusSubject {
                name: subject_name.clone(),
                code: String::new(),
                aliases: Vec::new(),
                topics: Vec::new(),
            });
            subjects.len() - 1
        });
        if topic_name.is_empty() {
            subjects[at].code = code;
            subjects[at].aliases = aliases;
        } else {
            subjects[at].topics.push(SyllabusTopic { name: topic_name, code, aliases });
        }
    }

    Ok(Syllabus {
        id: id.to_string(),
        name,
        is_active: is_active == 1,
        is_builtin: is_builtin == 1,
        created_at,
        target_date,
        subjects,
    })
}

fn compute_exam_readiness(
    conn: &Connection,
    syllabus: &Syllabus,
    unit_count: i64,
    covered_count: i64,
    target_date: i64,
    now: i64,
) -> Result<ExamReadiness, DbError> {
    let days_remaining = (target_date - now).div_euclid(SECONDS_PER_DAY);
    let horizon = target_date.max(now);
    let in_syllabus = |subject_name: Option<&str>| -> bool {
        subject_name.is_some_and(|name| {
            let key = match_key(name);
            syllabus
                .subjects
                .iter()
                .any(|s| names_match(&key, &s.name, &s.code, &s.aliases))
        })
    };

    let mut card_stmt = conn.prepare(
        "SELECT f.interval_days, f.last_reviewed_at, f.due_at, s.name
         FROM flashcards f
         JOIN explainers e ON e.id = f.explainer_id
         LEFT JOIN subjects s ON s.id = e.subject_id
         WHERE e.deleted_at IS NULL",
    )?;
    let cards: Vec<(i64, Option<i64>, i64, Option<String>)> = card_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut due_before_exam = 0_i64;
    let mut pulled_forward = 0_i64;
    let mut syllabus_recall_sum = 0.0_f64;
    let mut syllabus_card_count = 0_i64;
    let mut all_recall_sum = 0.0_f64;
    let mut all_card_count = 0_i64;

    for (interval_days, last_reviewed_at, due_at, subject_name) in cards {
        if due_at <= target_date {
            due_before_exam += 1;
        } else {
            pulled_forward += 1;
        }
        let r = retrievability(interval_days, last_reviewed_at, horizon);
        all_recall_sum += r;
        all_card_count += 1;
        if in_syllabus(subject_name.as_deref()) {
            syllabus_recall_sum += r;
            syllabus_card_count += 1;
        }
    }

    let mut lesson_stmt = conn.prepare(&format!(
        "SELECT s.name, {}
         FROM explainers e
         LEFT JOIN subjects s ON s.id = e.subject_id
         WHERE e.deleted_at IS NULL",
        live_mastery_sql("e", horizon)
    ))?;
    let lessons: Vec<(Option<String>, f64)> = lesson_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut syllabus_mastery_sum = 0.0_f64;
    let mut syllabus_lesson_count = 0_i64;
    let mut all_mastery_sum = 0.0_f64;
    let mut all_lesson_count = 0_i64;
    for (subject_name, mastery) in lessons {
        all_mastery_sum += mastery;
        all_lesson_count += 1;
        if in_syllabus(subject_name.as_deref()) {
            syllabus_mastery_sum += mastery;
            syllabus_lesson_count += 1;
        }
    }

    let mut trap_stmt = conn.prepare(
        "SELECT s.name
         FROM misconceptions m
         JOIN explainers e ON e.id = m.explainer_id
         LEFT JOIN subjects s ON s.id = e.subject_id
         WHERE m.resolved_at IS NULL AND e.deleted_at IS NULL",
    )?;
    let traps: Vec<Option<String>> = trap_stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let syllabus_traps = traps.iter().filter(|s| in_syllabus(s.as_deref())).count() as i64;
    let open_traps = if syllabus_lesson_count > 0 {
        syllabus_traps
    } else {
        traps.len() as i64
    };

    let recall_ratio = if syllabus_card_count > 0 {
        syllabus_recall_sum / syllabus_card_count as f64
    } else if syllabus_lesson_count > 0 {
        syllabus_mastery_sum / syllabus_lesson_count as f64
    } else if all_card_count > 0 {
        all_recall_sum / all_card_count as f64
    } else if all_lesson_count > 0 {
        all_mastery_sum / all_lesson_count as f64
    } else {
        0.0
    };

    let coverage_ratio = if unit_count > 0 {
        (covered_count as f64 / unit_count as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let trap_penalty = (open_traps as f64 * 0.05).min(0.30);
    let base_readiness = if unit_count > 0 {
        0.40 * coverage_ratio + 0.60 * recall_ratio
    } else {
        recall_ratio
    };
    let readiness_score = (base_readiness - trap_penalty).clamp(0.0, 1.0);
    let sprint_count = due_before_exam + pulled_forward;
    let horizon_days = days_remaining.max(1);
    let daily_target = if sprint_count == 0 {
        0
    } else {
        (sprint_count + horizon_days - 1) / horizon_days
    };

    Ok(ExamReadiness {
        target_date,
        days_remaining,
        readiness_pct: (readiness_score * 100.0).round() as i64,
        coverage_pct: (coverage_ratio * 100.0).round() as i64,
        recall_pct: (recall_ratio * 100.0).round() as i64,
        due_before_exam,
        pulled_forward,
        sprint_count,
        open_traps,
        uncovered_units: (unit_count - covered_count).max(0),
        daily_target,
    })
}

fn active_syllabus_id(conn: &Connection) -> Result<Option<String>, DbError> {
    conn.query_row("SELECT id FROM syllabi WHERE is_active = 1 LIMIT 1", [], |r| r.get(0))
        .optional()
        .map_err(DbError::from)
}

impl DidactumDb {
    /// Every stored syllabus, built-in first.
    pub fn list_syllabi(&self) -> Result<Vec<SyllabusSummary>, DbError> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.id, s.name, s.is_active, s.is_builtin, s.created_at, s.target_date,
                        COALESCE(SUM(CASE WHEN n.topic_name = '' THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN n.topic_name != '' THEN 1 ELSE 0 END), 0)
                 FROM syllabi s
                 LEFT JOIN syllabus_nodes n ON n.syllabus_id = s.id
                 GROUP BY s.id
                 ORDER BY s.is_builtin DESC, s.created_at ASC, lower(s.name) ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(SyllabusSummary {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        is_active: r.get::<_, i64>(2)? == 1,
                        is_builtin: r.get::<_, i64>(3)? == 1,
                        created_at: r.get(4)?,
                        target_date: r.get(5)?,
                        subject_count: r.get(6)?,
                        topic_count: r.get(7)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn get_syllabus(&self, id: &str) -> Result<Syllabus, DbError> {
        self.read(|conn| load_syllabus(conn, id.trim()))
    }

    /// The syllabus lessons are filed under, or `None` when the learner switched it off.
    pub fn active_syllabus(&self) -> Result<Option<Syllabus>, DbError> {
        self.read(|conn| match active_syllabus_id(conn)? {
            Some(id) => load_syllabus(conn, &id).map(Some),
            None => Ok(None),
        })
    }

    /// Per-subject and per-unit lesson counts, mastery, due cards and uncovered units of the
    /// active syllabus, matched by name, code or alias. `None` when no syllabus is active.
    pub fn syllabus_coverage(&self) -> Result<Option<SyllabusCoverage>, DbError> {
        let Some(syllabus) = self.active_syllabus()? else { return Ok(None) };
        let now = now_secs();
        let rows: Vec<(String, Option<String>, f64, i64)> = self.read(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT s.name, t.name, {}, {}
                 FROM explainers e
                 JOIN subjects s ON s.id = e.subject_id
                 LEFT JOIN topics t ON t.id = e.topic_id
                 WHERE e.deleted_at IS NULL",
                live_mastery_sql("e", now),
                due_cards_sql("e.id", 1),
            ))?;
            let rows = stmt
                .query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;
        let mut subjects_tally: Vec<Tally> = syllabus.subjects.iter().map(|_| Tally::default()).collect();
        let mut units_tally: Vec<Vec<Tally>> = syllabus
            .subjects
            .iter()
            .map(|s| s.topics.iter().map(|_| Tally::default()).collect())
            .collect();
        for (subject_name, topic_name, mastery, due) in rows {
            let key = match_key(&subject_name);
            let Some(si) = syllabus
                .subjects
                .iter()
                .position(|s| names_match(&key, &s.name, &s.code, &s.aliases))
            else {
                continue;
            };
            subjects_tally[si].add(mastery, due);
            if let Some(topic_name) = topic_name {
                let tkey = match_key(&topic_name);
                if let Some(ti) = syllabus.subjects[si]
                    .topics
                    .iter()
                    .position(|t| names_match(&tkey, &t.name, &t.code, &t.aliases))
                {
                    units_tally[si][ti].add(mastery, due);
                }
            }
        }
        let mut unit_count = 0;
        let mut covered_count = 0;
        let subjects = syllabus
            .subjects
            .iter()
            .enumerate()
            .map(|(si, subject)| {
                let units: Vec<CoverageUnit> = subject
                    .topics
                    .iter()
                    .zip(&units_tally[si])
                    .map(|(t, tally)| CoverageUnit {
                        name: t.name.clone(),
                        lesson_count: tally.lessons,
                        avg_mastery: tally.avg(),
                        due_cards: tally.due,
                    })
                    .collect();
                unit_count += units.len() as i64;
                covered_count += units.iter().filter(|u| u.lesson_count > 0).count() as i64;
                let uncovered = units.iter().filter(|u| u.lesson_count == 0).map(|u| u.name.clone()).collect();
                let tally = &subjects_tally[si];
                CoverageSubject {
                    name: subject.name.clone(),
                    lesson_count: tally.lessons,
                    avg_mastery: tally.avg(),
                    due_cards: tally.due,
                    units,
                    uncovered,
                }
            })
            .collect();
        let readiness = match syllabus.target_date {
            Some(target_date) => Some(self.read(|conn| {
                compute_exam_readiness(conn, &syllabus, unit_count, covered_count, target_date, now)
            })?),
            None => None,
        };
        Ok(Some(SyllabusCoverage {
            syllabus_id: syllabus.id,
            syllabus_name: syllabus.name,
            unit_count,
            covered_count,
            target_date: syllabus.target_date,
            readiness,
            subjects,
        }))
    }

    /// Sets or clears the optional exam `target_date` (Unix seconds) on a syllabus.
    pub fn set_syllabus_target_date(
        &self,
        id: &str,
        target_date: Option<i64>,
    ) -> Result<Syllabus, DbError> {
        let id = id.trim();
        if let Some(ts) = target_date {
            if ts <= 0 {
                return Err(DbError::InvalidInput("target_date must be a positive Unix timestamp".to_string()));
            }
        }
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE syllabi SET target_date = ?1 WHERE id = ?2",
                params![target_date, id],
            )?;
            if changed == 0 {
                return Err(DbError::NotFound(format!("syllabus '{id}' not found")));
            }
            Ok(())
        })?;
        self.get_syllabus(id)
    }

    /// Sets or clears `target_date` on the currently active syllabus. Returns `Ok(None)` when no
    /// syllabus is active and `target_date` is `None`; errors if setting a date with no active syllabus.
    pub fn set_active_syllabus_target_date(
        &self,
        target_date: Option<i64>,
    ) -> Result<Option<Syllabus>, DbError> {
        let active_id = self.read(active_syllabus_id)?;
        let Some(id) = active_id else {
            if target_date.is_some() {
                return Err(DbError::InvalidInput(
                    "no active syllabus: choose or import a syllabus first".to_string(),
                ));
            }
            return Ok(None);
        };
        self.set_syllabus_target_date(&id, target_date).map(Some)
    }

    /// Deterministic exam-horizon readiness for the active syllabus, or `None` if no syllabus or
    /// no target date is set.
    pub fn exam_readiness(&self) -> Result<Option<ExamReadiness>, DbError> {
        Ok(self.syllabus_coverage()?.and_then(|c| c.readiness))
    }

    /// Makes `id` the active syllabus; `None` switches enforcement off.
    pub fn set_active_syllabus(&self, id: Option<&str>) -> Result<Option<Syllabus>, DbError> {
        let id = id.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        self.write_tx(|tx| {
            if let Some(id) = &id {
                let exists: Option<String> = tx
                    .query_row("SELECT id FROM syllabi WHERE id = ?1", params![id], |r| r.get(0))
                    .optional()?;
                if exists.is_none() {
                    return Err(DbError::NotFound(format!("syllabus '{id}' not found")));
                }
            }
            tx.execute("UPDATE syllabi SET is_active = 0 WHERE is_active = 1", [])?;
            if let Some(id) = &id {
                tx.execute("UPDATE syllabi SET is_active = 1 WHERE id = ?1", params![id])?;
            }
            Ok(())
        })?;
        self.active_syllabus()
    }

    /// Stores a school syllabus and, with `activate`, files lessons under it from now on.
    pub fn import_syllabus(
        &self,
        name: &str,
        subjects: &[SyllabusSubject],
        activate: bool,
    ) -> Result<Syllabus, DbError> {
        let name = clip(name);
        if name.is_empty() {
            return Err(DbError::InvalidInput("syllabus name cannot be empty".to_string()));
        }
        if subjects.iter().all(|s| s.name.trim().is_empty()) {
            return Err(DbError::InvalidInput(
                "no subjects or units were found: use headings, 'Unit 1: ...' lines or a bulleted list".to_string(),
            ));
        }
        let id = self.write_tx(|tx| insert_syllabus(tx, &name, false, activate, subjects, now_secs()))?;
        self.get_syllabus(&id)
    }

    /// Deletes an imported syllabus. The built-in one stays (switch it off instead); deleting
    /// the active syllabus makes the built-in one active again.
    pub fn delete_syllabus(&self, id: &str) -> Result<(), DbError> {
        let id = id.trim();
        self.write_tx(|tx| {
            let row: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT is_builtin, is_active FROM syllabi WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (builtin, active) =
                row.ok_or_else(|| DbError::NotFound(format!("syllabus '{id}' not found")))?;
            if builtin == 1 {
                return Err(DbError::Conflict(
                    "the Standard Syllabus is built in: switch to another syllabus instead of deleting it".to_string(),
                ));
            }
            tx.execute("DELETE FROM syllabi WHERE id = ?1", params![id])?;
            if active == 1 {
                tx.execute("UPDATE syllabi SET is_active = 1 WHERE is_builtin = 1", [])?;
            }
            Ok(())
        })
    }

    /// Files every unfiled lesson (no subject, a "General"-style subject, or a subject that is
    /// really the learner's question) under the active syllabus by keyword match. Lessons no
    /// unit clearly matches stay put. Emptied placeholder subjects are removed. One undo
    /// snapshot is kept; [`DidactumDb::undo_reclassify`] restores it.
    pub fn reclassify_uncategorized_explainers(&self) -> Result<ReclassifyReport, DbError> {
        let syllabus = self
            .active_syllabus()?
            .ok_or_else(|| DbError::InvalidInput("no active syllabus: choose one first".to_string()))?;
        let now = now_secs();

        self.write_tx(|tx| {
            let candidates = load_unfiled(tx)?;
            let mut snapshot = ReclassifySnapshot {
                batch_id: new_id(),
                moves: Vec::new(),
                created_subject_ids: Vec::new(),
                created_topic_ids: Vec::new(),
                removed_subjects: Vec::new(),
            };
            let mut moved = Vec::new();
            let mut unmatched = Vec::new();
            let mut vacated: HashSet<String> = HashSet::new();

            for item in candidates {
                let Some((subject, topic)) = classify_explainer(&syllabus, &item) else {
                    unmatched.push(item.title);
                    continue;
                };
                let subject_id = match resolve_subject_id(tx, &subject.name)? {
                    Some(id) => id,
                    None => {
                        let id = resolve_or_create_subject(tx, &subject.name, None, None, None, now)?;
                        snapshot.created_subject_ids.push(id.clone());
                        id
                    }
                };
                let topic_id = match topic {
                    Some(topic) => Some(match resolve_topic_id(tx, &subject_id, &topic.name)? {
                        Some(id) => id,
                        None => {
                            let id = resolve_or_create_topic(tx, &subject_id, &topic.name, None, now)?;
                            snapshot.created_topic_ids.push(id.clone());
                            id
                        }
                    }),
                    None => None,
                };
                tx.execute(
                    "UPDATE explainers SET subject_id = ?1, topic_id = ?2, updated_at = ?3 WHERE id = ?4",
                    params![subject_id, topic_id, now, item.id],
                )?;
                sync_explainer_fts(tx, &item.id)?;
                if let Some(old) = &item.subject_id {
                    vacated.insert(old.clone());
                }
                snapshot.moves.push(MoveRecord {
                    explainer_id: item.id.clone(),
                    subject_id: item.subject_id,
                    topic_id: item.topic_id,
                });
                moved.push(ReclassifiedExplainer {
                    explainer_id: item.id,
                    title: item.title,
                    subject_name: subject.name.clone(),
                    topic_name: topic.map(|t| t.name.clone()),
                });
            }

            for subject_id in vacated {
                if let Some(row) = remove_if_empty(tx, &subject_id)? {
                    snapshot.removed_subjects.push(row);
                }
            }

            let batch_id = if moved.is_empty() {
                None
            } else {
                let value = serde_json::to_string(&snapshot)?;
                tx.execute(
                    "INSERT INTO settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                    params![SETTING_RECLASSIFY_UNDO, value, now],
                )?;
                Some(snapshot.batch_id)
            };
            Ok(ReclassifyReport { batch_id, moved, unmatched })
        })
    }

    /// Restores the lessons the last reclassification moved, recreates the placeholder subjects
    /// it removed and drops the subjects/topics it created that are now empty. Returns how many
    /// lessons went back. `batch_id`, when given, must name that last run.
    pub fn undo_reclassify(&self, batch_id: Option<&str>) -> Result<usize, DbError> {
        let now = now_secs();
        self.write_tx(|tx| {
            let raw: Option<String> = tx
                .query_row(
                    "SELECT value_json FROM settings WHERE key = ?1",
                    params![SETTING_RECLASSIFY_UNDO],
                    |r| r.get(0),
                )
                .optional()?;
            let snapshot: ReclassifySnapshot = match raw {
                Some(raw) => serde_json::from_str(&raw)?,
                None => return Err(DbError::NotFound("there is no reclassification to undo".to_string())),
            };
            if batch_id.is_some_and(|b| b.trim() != snapshot.batch_id) {
                return Err(DbError::Conflict("only the most recent reclassification can be undone".to_string()));
            }

            for subject in &snapshot.removed_subjects {
                tx.execute(
                    "INSERT OR IGNORE INTO subjects (id, slug, name, color, icon, sort_order, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        subject.id, subject.slug, subject.name, subject.color, subject.icon,
                        subject.sort_order, subject.created_at, subject.updated_at
                    ],
                )?;
                for topic in &subject.topics {
                    tx.execute(
                        "INSERT OR IGNORE INTO topics (id, subject_id, slug, name, sort_order, created_at, updated_at)
                         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7 WHERE EXISTS (SELECT 1 FROM subjects WHERE id = ?2)",
                        params![
                            topic.id, subject.id, topic.slug, topic.name,
                            topic.sort_order, topic.created_at, topic.updated_at
                        ],
                    )?;
                }
            }

            let mut restored = 0;
            for mv in &snapshot.moves {
                let subject_id = existing(tx, "subjects", mv.subject_id.as_deref())?;
                let topic_id = existing(tx, "topics", mv.topic_id.as_deref())?;
                let changed = tx.execute(
                    "UPDATE explainers SET subject_id = ?1, topic_id = ?2, updated_at = ?3 WHERE id = ?4",
                    params![subject_id, topic_id, now, mv.explainer_id],
                )?;
                if changed > 0 {
                    sync_explainer_fts(tx, &mv.explainer_id)?;
                    restored += 1;
                }
            }

            for topic_id in &snapshot.created_topic_ids {
                tx.execute(
                    "DELETE FROM topics WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM explainers WHERE topic_id = ?1)",
                    params![topic_id],
                )?;
            }
            for subject_id in &snapshot.created_subject_ids {
                tx.execute(
                    "DELETE FROM subjects WHERE id = ?1
                       AND NOT EXISTS (SELECT 1 FROM explainers WHERE subject_id = ?1)
                       AND NOT EXISTS (SELECT 1 FROM topics WHERE subject_id = ?1)",
                    params![subject_id],
                )?;
            }
            tx.execute("DELETE FROM settings WHERE key = ?1", params![SETTING_RECLASSIFY_UNDO])?;
            Ok(restored)
        })
    }

    /// The batch id of the reclassification that can still be undone, if any.
    pub fn pending_reclassify_undo(&self) -> Result<Option<String>, DbError> {
        Ok(self
            .get_setting(SETTING_RECLASSIFY_UNDO)?
            .and_then(|v: Value| v.get("batchId").and_then(Value::as_str).map(str::to_string)))
    }

    /// Matches a candidate lesson or deck against the active syllabus using the same
    /// deterministic keyword scorer as [`Self::reclassify_uncategorized_explainers`].
    pub fn classify_under_active_syllabus(
        &self,
        title: &str,
        summary: &str,
        tags: &[String],
        placement: &str,
        body: &str,
    ) -> Result<Option<(String, Option<String>)>, DbError> {
        let Some(syllabus) = self.active_syllabus()? else {
            return Ok(None);
        };
        let item = UnfiledExplainer {
            id: String::new(),
            title: title.to_string(),
            summary: summary.to_string(),
            tags: tags.join(", "),
            placement: placement.to_string(),
            body: body.chars().take(2000).collect(),
            subject_id: None,
            topic_id: None,
        };
        Ok(classify_explainer(&syllabus, &item)
            .map(|(subject, topic)| (subject.name.clone(), topic.map(|t| t.name.clone()))))
    }

    /// Snaps explicit subject/topic overrides onto the active syllabus's canonical names when matched.
    pub fn snap_category_to_active_syllabus(
        &self,
        subject: Option<&str>,
        topic: Option<&str>,
    ) -> Result<(Option<String>, Option<String>), DbError> {
        let clean_sub = subject.map(str::trim).filter(|s| !s.is_empty());
        let clean_top = topic.map(str::trim).filter(|s| !s.is_empty());
        let Some(syllabus) = self.active_syllabus()? else {
            return Ok((clean_sub.map(str::to_string), clean_top.map(str::to_string)));
        };
        if let Some(sub_raw) = clean_sub {
            if let Some(sub) = syllabus.find_subject(sub_raw) {
                let snapped_topic = clean_top.map(|top_raw| {
                    syllabus
                        .find_topic(sub, top_raw)
                        .map(|t| t.name.clone())
                        .unwrap_or_else(|| top_raw.to_string())
                });
                return Ok((Some(sub.name.clone()), snapped_topic));
            }
            return Ok((Some(sub_raw.to_string()), clean_top.map(str::to_string)));
        }
        if let Some(top_raw) = clean_top {
            if let Some((sub, top)) = syllabus.find_topic_anywhere(top_raw) {
                return Ok((Some(sub.name.clone()), Some(top.name.clone())));
            }
            return Ok((None, Some(top_raw.to_string())));
        }
        Ok((None, None))
    }
}

fn existing(tx: &Transaction<'_>, table: &str, id: Option<&str>) -> Result<Option<String>, DbError> {
    let Some(id) = id else { return Ok(None) };
    let sql = format!("SELECT id FROM {table} WHERE id = ?1");
    tx.query_row(&sql, params![id], |r| r.get(0)).optional().map_err(DbError::from)
}

/// Removes a placeholder subject ("General", a prompt echo) the run emptied. Returns its row
/// (with topics) for undo; real subjects and non-empty ones are left alone.
fn remove_if_empty(tx: &Transaction<'_>, subject_id: &str) -> Result<Option<SubjectRow>, DbError> {
    let row = tx
        .query_row(
            "SELECT id, slug, name, color, icon, sort_order, created_at, updated_at FROM subjects WHERE id = ?1",
            params![subject_id],
            |r| {
                Ok(SubjectRow {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    name: r.get(2)?,
                    color: r.get(3)?,
                    icon: r.get(4)?,
                    sort_order: r.get(5)?,
                    created_at: r.get(6)?,
                    updated_at: r.get(7)?,
                    topics: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut row) = row else { return Ok(None) };
    if !(is_generic_subject(&row.name) || looks_like_prompt_echo(&row.name)) {
        return Ok(None);
    }
    let in_use: i64 = tx.query_row(
        "SELECT COUNT(*) FROM explainers WHERE subject_id = ?1
            OR topic_id IN (SELECT id FROM topics WHERE subject_id = ?1)",
        params![subject_id],
        |r| r.get(0),
    )?;
    if in_use > 0 {
        return Ok(None);
    }
    let mut stmt = tx.prepare(
        "SELECT id, slug, name, sort_order, created_at, updated_at FROM topics WHERE subject_id = ?1",
    )?;
    row.topics = stmt
        .query_map(params![subject_id], |r| {
            Ok(TopicRow {
                id: r.get(0)?,
                slug: r.get(1)?,
                name: r.get(2)?,
                sort_order: r.get(3)?,
                created_at: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    tx.execute("DELETE FROM subjects WHERE id = ?1", params![subject_id])?;
    Ok(Some(row))
}

struct UnfiledExplainer {
    id: String,
    title: String,
    summary: String,
    tags: String,
    placement: String,
    body: String,
    subject_id: Option<String>,
    topic_id: Option<String>,
}

fn load_unfiled(tx: &Transaction<'_>) -> Result<Vec<UnfiledExplainer>, DbError> {
    let mut stmt = tx.prepare(
        "SELECT e.id, e.title, e.summary, e.tags_json, s.name, t.name, substr(e.body_text, 1, 2000),
                e.subject_id, e.topic_id
         FROM explainers e
         LEFT JOIN subjects s ON s.id = e.subject_id
         LEFT JOIN topics t ON t.id = e.topic_id
         WHERE e.deleted_at IS NULL
         ORDER BY e.created_at ASC, e.id ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(rows
        .into_iter()
        .filter(|row| match &row.4 {
            None => true,
            Some(subject) => is_generic_subject(subject) || looks_like_prompt_echo(subject),
        })
        .map(|(id, title, summary, tags_json, subject, topic, body, subject_id, topic_id)| {
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            UnfiledExplainer {
                id,
                title,
                summary,
                tags: tags.join(", "),
                placement: [subject.unwrap_or_default(), topic.unwrap_or_default()].join(", "),
                body,
                subject_id,
                topic_id,
            }
        })
        .collect())
}

/// Picks the clearly best (subject, unit) for a lesson by where syllabus names and keywords
/// appear: title 3, summary/tags/old placement 2, the opening of the body 1. A subject needs a
/// score of 3 and a strict lead; a unit needs 2 and a strict lead, else the lesson is filed
/// under the subject alone.
fn classify_explainer<'a>(
    syllabus: &'a Syllabus,
    item: &UnfiledExplainer,
) -> Option<(&'a SyllabusSubject, Option<&'a SyllabusTopic>)> {
    let fields = [
        (Haystack::new(&item.title), 3),
        (Haystack::new(&item.summary), 2),
        (Haystack::new(&item.tags), 2),
        (Haystack::new(&item.placement), 2),
        (Haystack::new(&item.body), 1),
    ];
    let score = |terms: &[String]| -> i32 {
        let keys: Vec<String> = terms.iter().map(|t| match_key(t)).collect();
        fields
            .iter()
            .filter(|(hay, _)| keys.iter().any(|k| hay.contains(k)))
            .map(|(_, w)| *w)
            .sum()
    };

    let mut ranked: Vec<(i32, &SyllabusSubject, Option<&SyllabusTopic>)> = syllabus
        .subjects
        .iter()
        .map(|subject| {
            let mut own = vec![subject.name.clone()];
            own.extend(subject.aliases.iter().cloned());
            let subject_score = score(&own);
            let mut topics: Vec<(i32, &SyllabusTopic)> = subject
                .topics
                .iter()
                .map(|t| {
                    let mut terms = vec![t.name.clone()];
                    terms.extend(t.aliases.iter().cloned());
                    (score(&terms), t)
                })
                .collect();
            topics.sort_by_key(|t| std::cmp::Reverse(t.0));
            let best = topics.first().map(|t| t.0).unwrap_or(0);
            let runner_up = topics.get(1).map(|t| t.0).unwrap_or(0);
            let topic = (best >= 2 && best > runner_up).then(|| topics[0].1);
            (subject_score + best, subject, topic)
        })
        .collect();
    ranked.sort_by_key(|r| std::cmp::Reverse(r.0));
    let (best, subject, topic) = *ranked.first()?;
    let runner_up = ranked.get(1).map(|r| r.0).unwrap_or(0);
    (best >= 3 && best > runner_up).then_some((subject, topic))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CreateExplainerInput;
    use protocol::types::{Difficulty, ExplainerKind};

    fn lesson(db: &DidactumDb, title: &str, subject: Option<&str>, topic: Option<&str>) -> String {
        db.create_explainer(CreateExplainerInput {
            title: title.to_string(),
            slug: None,
            kind: ExplainerKind::Lesson,
            difficulty: Difficulty::Introductory,
            summary: String::new(),
            subject: subject.map(str::to_string),
            topic: topic.map(str::to_string),
            tags: Vec::new(),
            pinned: false,
            html_body: format!("<h1>{title}</h1>"),
            version_note: None,
            state: None,
            store: None,
        })
        .unwrap()
        .summary
        .id
    }

    fn placement(db: &DidactumDb, id: &str) -> (Option<String>, Option<String>) {
        let s = db.get_explainer(id).unwrap().summary;
        (s.subject_name, s.topic_name)
    }

    #[test]
    fn coverage_counts_filed_lessons_and_lists_uncovered_units() {
        let db = DidactumDb::open_in_memory().unwrap();
        let before = db.syllabus_coverage().unwrap().expect("standard syllabus is active");
        assert!(before.unit_count > 0);
        assert_eq!(before.covered_count, 0);
        let subject = before.subjects.iter().find(|s| !s.units.is_empty()).unwrap().clone();
        let unit = subject.units[0].name.clone();
        lesson(&db, "First lesson", Some(&subject.name), Some(&unit));
        let after = db.syllabus_coverage().unwrap().unwrap();
        let s = after.subjects.iter().find(|s| s.name == subject.name).unwrap();
        assert_eq!(s.lesson_count, 1);
        assert_eq!(s.units[0].lesson_count, 1);
        assert!(!s.uncovered.contains(&unit));
        assert_eq!(s.uncovered.len(), subject.units.len() - 1);
        assert_eq!(after.covered_count, 1);
        db.set_active_syllabus(None).unwrap();
        assert!(db.syllabus_coverage().unwrap().is_none());
    }

    #[test]
    fn the_standard_syllabus_is_active_on_a_new_library_and_adds_no_empty_folders() {
        let db = DidactumDb::open_in_memory().unwrap();
        let active = db.active_syllabus().unwrap().expect("seeded");
        assert!(active.is_builtin);
        assert_eq!(active.subjects.len(), 15);
        for subject in &active.subjects {
            assert!((6..=10).contains(&subject.topics.len()), "{} has {} units", subject.name, subject.topics.len());
        }
        assert!(db.list_subjects_tree().unwrap().is_empty(), "the library must stay empty");
    }

    #[test]
    fn subject_aliases_are_unambiguous_and_no_canonical_name_reads_as_a_prompt() {
        let pack = standard_syllabus();
        let mut owner: HashMap<String, &str> = HashMap::new();
        for subject in &pack {
            assert!(!looks_like_prompt_echo(&subject.name), "{}", subject.name);
            for topic in &subject.topics {
                assert!(!looks_like_prompt_echo(&topic.name), "{}", topic.name);
            }
            for name in std::iter::once(&subject.name).chain(&subject.aliases) {
                if let Some(prev) = owner.insert(match_key(name), &subject.name) {
                    assert_eq!(prev, subject.name, "alias '{name}' names two subjects");
                }
            }
        }
    }

    #[test]
    fn shorthands_and_other_languages_snap_to_the_canonical_subject() {
        let syllabus = Syllabus {
            id: String::new(),
            name: String::new(),
            is_active: true,
            is_builtin: true,
            created_at: 0,
            target_date: None,
            subjects: standard_syllabus(),
        };
        for (raw, canonical) in [
            ("AP Bio", "Biology"),
            ("ap biology", "Biology"),
            ("الفيزياء", "Physics"),
            ("物理", "Physics"),
            ("Biología", "Biology"),
            ("Mathématiques", "Mathematics"),
            ("APUSH", "US History & Civics"),
            ("earth and environmental science", "Earth & Environmental Science"),
        ] {
            assert_eq!(syllabus.find_subject(raw).map(|s| s.name.as_str()), Some(canonical), "{raw}");
        }
        let (subject, topic) = syllabus.find_topic_anywhere("Calculus").unwrap();
        assert_eq!((subject.name.as_str(), topic.name.as_str()), ("Mathematics", "Calculus"));
        assert!(syllabus.find_subject("Underwater Basket Weaving").is_none());
    }

    #[test]
    fn prompt_echoes_are_recognised_and_real_names_are_not() {
        for echo in [
            "Explain why the sky is blue?",
            "Why is the sky blue",
            "Help me with my algebra homework",
            "Help with photosynthesis",
            "how to solve quadratics",
            "can you teach me calculus",
            "Explaining Newton's laws",
        ] {
            assert!(looks_like_prompt_echo(echo), "{echo}");
        }
        for name in ["Biology", "AP Bio", "Optics & Waves", "Mechanics & Motion", "Statistics & Probability", "物理"] {
            assert!(!looks_like_prompt_echo(name), "{name}");
        }
    }

    #[test]
    fn the_outline_parser_reads_headings_units_and_bullets() {
        let text = "\
AP Biology Syllabus 2025-2026
Ms. Rivera, Room 204

## Grading
- Tests 50%
- Labs 30%

Unit 1: Chemistry of Life
- Water and carbon
- Macromolecules
Unit 2 - Cell Structure and Function
Chapter 3. Cellular Energetics
* Photosynthesis
";
        let subjects = parse_syllabus_outline(text, "pasted.txt");
        assert_eq!(subjects.len(), 1);
        let bio = &subjects[0];
        assert_eq!(bio.name, "AP Biology");
        assert!(bio.aliases.iter().any(|a| a == "Biology"), "a standard discipline keeps its canonical name");
        let names: Vec<&str> = bio.topics.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Chemistry of Life", "Cell Structure and Function", "Cellular Energetics"]);
        assert_eq!(bio.topics[0].code, "Unit 1");
        assert_eq!(bio.topics[0].aliases, ["Water and carbon", "Macromolecules"]);
        assert_eq!(bio.topics[2].aliases, ["Photosynthesis"]);

        let multi = parse_syllabus_outline(
            "# Grade 9\n\n## Mathematics\n1. Linear equations\n2. Geometry basics\n\n## Physics\n- Forces\n- Energy\n",
            "School",
        );
        let shape: Vec<(&str, usize)> = multi.iter().map(|s| (s.name.as_str(), s.topics.len())).collect();
        assert_eq!(shape, [("Mathematics", 2), ("Physics", 2)]);
        assert_eq!(multi[1].topics[1].name, "Energy", "a heading's bullets are its units");
    }

    #[test]
    fn imported_syllabi_switch_and_the_built_in_one_cannot_be_deleted() {
        let db = DidactumDb::open_in_memory().unwrap();
        let builtin = db.active_syllabus().unwrap().unwrap();
        let school = db
            .import_syllabus("Lincoln High", &parse_syllabus_outline("# Chemistry\n- Atoms\n- Bonds", "x"), true)
            .unwrap();
        assert_eq!(db.active_syllabus().unwrap().unwrap().id, school.id);
        assert_eq!(db.list_syllabi().unwrap().len(), 2);
        assert!(matches!(db.delete_syllabus(&builtin.id), Err(DbError::Conflict(_))));
        db.delete_syllabus(&school.id).unwrap();
        assert_eq!(db.active_syllabus().unwrap().unwrap().id, builtin.id, "the built-in syllabus takes over");
        assert!(db.set_active_syllabus(None).unwrap().is_none());
        assert!(db.list_subjects_tree().unwrap().is_empty());
    }

    #[test]
    fn reclassify_files_unfiled_lessons_under_the_syllabus_and_undo_puts_them_back() {
        let db = DidactumDb::open_in_memory().unwrap();
        let sky = lesson(&db, "Why the Sky Is Blue: Rayleigh Scattering", None, None);
        let cells = lesson(&db, "Mitosis step by step", Some("General"), Some("misc"));
        let echo = lesson(&db, "Solving quadratic equations", Some("Help me with my algebra homework"), None);
        let filed = lesson(&db, "Stars", Some("Astronomy Club"), None);
        let vague = lesson(&db, "Notes from Tuesday", None, None);

        let report = db.reclassify_uncategorized_explainers().unwrap();
        assert_eq!(report.moved.len(), 3);
        assert_eq!(report.unmatched, ["Notes from Tuesday"]);
        assert_eq!(placement(&db, &sky), (Some("Physics".into()), Some("Optics & Waves".into())));
        assert_eq!(placement(&db, &cells), (Some("Biology".into()), Some("Cell Biology".into())));
        assert_eq!(placement(&db, &echo), (Some("Mathematics".into()), Some("Algebra".into())));
        assert_eq!(placement(&db, &filed), (Some("Astronomy Club".into()), None), "filed lessons are left alone");
        assert_eq!(placement(&db, &vague), (None, None));
        let names: Vec<String> = db.list_subjects_tree().unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["Astronomy Club", "Biology", "Mathematics", "Physics"], "emptied placeholders are gone");

        let restored = db.undo_reclassify(report.batch_id.as_deref()).unwrap();
        assert_eq!(restored, 3);
        assert_eq!(placement(&db, &sky), (None, None));
        assert_eq!(placement(&db, &cells), (Some("General".into()), Some("misc".into())));
        assert_eq!(placement(&db, &echo), (Some("Help me with my algebra homework".into()), None));
        let mut names: Vec<String> = db.list_subjects_tree().unwrap().into_iter().map(|s| s.name).collect();
        names.sort();
        assert_eq!(names, ["Astronomy Club", "General", "Help me with my algebra homework"]);
        assert!(db.pending_reclassify_undo().unwrap().is_none());
        assert!(matches!(db.undo_reclassify(None), Err(DbError::NotFound(_))));
    }

    #[test]
    fn unspaced_script_ranges_match_arabic_clitics_hangul_kana_and_han_ext() {
        let db = DidactumDb::open_in_memory().unwrap();
        let ar = lesson(&db, "والفيزياء الحديثة", None, None);
        let ko = lesson(&db, "물리학개론", None, None);
        let report = db.reclassify_uncategorized_explainers().unwrap();
        assert_eq!(report.moved.len(), 2);
        assert_eq!(placement(&db, &ar).0.as_deref(), Some("Physics"));
        assert_eq!(placement(&db, &ko).0.as_deref(), Some("Physics"));

        let halfwidth_hay = Haystack::new("ｺﾝﾋﾟｭｰﾀ入門");
        assert!(halfwidth_hay.contains("ｺﾝﾋﾟｭｰﾀ"));
        let ext_b_hay = Haystack::new("漢字𠀀テスト");
        assert!(ext_b_hay.contains("𠀀"));
    }
}
