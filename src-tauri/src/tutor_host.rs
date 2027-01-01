use std::sync::Arc;

use db::{
    looks_like_prompt_echo, match_key, CreateExplainerInput, DidactumDb, NewFlashcard,
    OrganizeExplainerInput, Syllabus,
};
use protocol::{
    ApiError, ConversationMatch, ConversationWindow, ExplainerDetail, ExplainerKind, LearnerProfile, LinkRelation, SearchHit, SearchQuery, Subject, Topic,
};
use protocol::locale::resolve_locale;
use protocol::validation::slugify;
use serde_json::Value;
use tutor::tools::{
    LibraryItemEntry, LibrarySubjectEntry, LibraryTopicEntry, OrganizeLibraryAction,
};
use tutor::{
    compile_flashcards_html, compile_quiz_html, sanitize_explainer_html, BoxFuture, BuildNote,
    BuildQueue, BuildReceipt, BuildRequest, ProcessedAttachment,
    CreateExplainerRequest, CreateFlashcardsRequest, CreateQuizRequest, ExplainerReadResult,
    ExplainerWriteResult, FlashcardsWriteResult, LibraryOutline, LinkConceptsRequest,
    LinkConceptsResult, LogMasteryRequest, LogMasteryResult, OrganizeLibraryRequest,
    InferenceSample, OrganizeLibraryResult, PatchExplainerRequest, SanitizerTally,
    SaveLearnerProfileRequest, SaveStageSessionRequest,
    SyllabusOutline, SyllabusOutlineSubject, TurnFault, TutorError, TutorHost,
    GuardBlockEvent,
};

use crate::profiles::ActiveProfile;
use crate::state::{AppEvent, AppState, LibraryChangedPayload};

/// Minimum cooldown between host `stage_pulse` semantic haptic callbacks (per P0 spec: >= 40 ms).
pub const STAGE_PULSE_MIN_INTERVAL_MS: u64 = 40;

const ALLOWED_STAGE_PULSES: &[&str] = &["tick", "snap", "thud", "heavy", "sticky", "detent"];

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod haptics_native {
    extern "C" {
        pub fn didactum_haptics_available() -> i32;
        pub fn didactum_haptic_perform(kind: i32) -> i32;
    }
}

/// Maps a semantic pulse name onto the native macOS haptic kind enum:
/// `0 = tick (Generic)`, `1 = snap (Alignment)`, `2 = thud (LevelChange)`.
pub fn stage_pulse_haptic_code(kind: &str) -> Option<i32> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "tick" | "detent" => Some(0),
        "snap" | "sticky" => Some(1),
        "thud" | "heavy" => Some(2),
        _ => None,
    }
}

/// Returns `true` when an Apple Force Touch actuator is detected on this Mac.
pub fn haptics_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        #[allow(unsafe_code)]
        // SAFETY: `didactum_haptics_available` takes no pointers and performs an IOKit query.
        let avail = unsafe { haptics_native::didactum_haptics_available() };
        avail == 1
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Fires a native macOS Force Touch haptic cue for a semantic Stage pulse kind.
/// Enforces a 40 ms minimum cooldown inside the native shim and acts as a safe no-op
/// when Force Touch hardware is absent.
pub fn perform_stage_pulse_haptic(kind: &str) -> bool {
    let Some(code) = stage_pulse_haptic_code(kind) else {
        return false;
    };
    #[cfg(target_os = "macos")]
    {
        #[allow(unsafe_code)]
        // SAFETY: `didactum_haptic_perform` takes only an i32 enum value and dispatches
        // to AppKit's main queue when Force Touch hardware is present.
        let rc = unsafe { haptics_native::didactum_haptic_perform(code) };
        rc == 1
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = code;
        false
    }
}

/// Rate-limiter helper backed by a caller-supplied atomic timestamp (used by `allow_stage_pulse`
/// and isolated unit tests).
pub(crate) fn allow_stage_pulse_with(
    last_ms: &std::sync::atomic::AtomicU64,
    kind: &str,
    now_ms: u64,
) -> Option<&'static str> {
    use std::sync::atomic::Ordering;

    let canonical = ALLOWED_STAGE_PULSES
        .iter()
        .copied()
        .find(|allowed| allowed.eq_ignore_ascii_case(kind.trim()))?;
    loop {
        let prev = last_ms.load(Ordering::Relaxed);
        if prev != 0 && now_ms.saturating_sub(prev) < STAGE_PULSE_MIN_INTERVAL_MS {
            return None;
        }
        if last_ms
            .compare_exchange_weak(prev, now_ms.max(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return Some(canonical);
        }
    }
}

static LAST_STAGE_PULSE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) static STAGE_PULSE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn reset_stage_pulse_limiter() {
    LAST_STAGE_PULSE_MS.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// Rate-limiter for host `stage_pulse` callbacks (>= 40 ms cooldown, semantic allowlist only).
pub fn allow_stage_pulse(kind: &str, now_ms: u64) -> Option<&'static str> {
    allow_stage_pulse_with(&LAST_STAGE_PULSE_MS, kind, now_ms)
}

/// Validates and rate-limits a semantic `stage_pulse` event from the Stage iframe, and triggers
/// the native macOS Force Touch haptic shim (rate-limited at 40 ms, safe no-op without Force Touch).
/// Returns the canonical semantic pulse name when accepted so the caller can broadcast
/// `didactum:stage-pulse` to frontend/host listeners.
pub fn handle_stage_pulse(kind: &str) -> Option<&'static str> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let pulse = allow_stage_pulse(kind, now_ms)?;
    let performed = perform_stage_pulse_haptic(pulse);
    tracing::debug!(pulse, performed, "stage_pulse semantic cue accepted");
    Some(pulse)
}

/// Builds a UTF-8-safe slug for a newly persisted Stage session.
pub(crate) fn stage_session_slug(title: &str, stage_id: &str) -> String {
    let prefix: String = stage_id.chars().take(12).collect();
    slugify(&format!("{title}-{prefix}"))
}

/// SQLite `settings` key holding the learner's bracketed profile.
pub const SETTING_LEARNER_PROFILE: &str = "learner_profile";

/// Longest a single bracket may be. Brackets are spliced into every system prompt.
const BRACKET_MAX_CHARS: usize = 240;

/// The saved learner profile, or `LearnerProfile::default()` when none is stored (or the stored
/// value no longer parses: a corrupt row must never stop the tutor from answering).
pub fn load_learner_profile(db: &DidactumDb) -> LearnerProfile {
    db.get_setting(SETTING_LEARNER_PROFILE)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<LearnerProfile>(v).ok())
        .map(retire_legacy_defaults)
        .unwrap_or_default()
}

/// Profiles saved before the neutral defaults hold the old placeholder text verbatim; read it as
/// the current default so a learner who never edited a bracket is not described as a Chicagoan.
fn retire_legacy_defaults(mut profile: LearnerProfile) -> LearnerProfile {
    let defaults = LearnerProfile::default();
    for (slot, legacy, current) in [
        (&mut profile.who, "student, late teen, Chicago", &defaults.who),
        (&mut profile.location, "Chicago, IL", &defaults.location),
        (&mut profile.risk, "medium, tell me the odds", &defaults.risk),
    ] {
        if slot == legacy {
            *slot = current.clone();
        }
    }
    profile
}

/// Collapse whitespace/newlines and cap each bracket; a blank bracket falls back to its default.
pub fn normalize_profile(profile: LearnerProfile) -> LearnerProfile {
    let defaults = LearnerProfile::default();
    let clean = |value: String, default: String| -> String {
        let one_line = value.split_whitespace().collect::<Vec<_>>().join(" ");
        let capped: String = one_line.chars().take(BRACKET_MAX_CHARS).collect();
        if capped.is_empty() {
            default
        } else {
            capped
        }
    };
    LearnerProfile {
        configured: profile.configured,
        who: clean(profile.who, defaults.who),
        location: clean(profile.location, defaults.location),
        use_case: clean(profile.use_case, defaults.use_case),
        level: clean(profile.level, defaults.level),
        answer_length: clean(profile.answer_length, defaults.answer_length),
        sources: clean(profile.sources, defaults.sources),
        hates: clean(profile.hates, defaults.hates),
        risk: clean(profile.risk, defaults.risk),
        // Always one of the twelve supported tags; names and regional tags map onto them.
        language: resolve_locale(&profile.language).code.to_string(),
    }
}

/// Normalize and persist the profile; returns what was stored.
pub fn store_learner_profile(
    db: &DidactumDb,
    profile: LearnerProfile,
) -> Result<LearnerProfile, ApiError> {
    let profile = normalize_profile(profile);
    let value: Value = serde_json::to_value(&profile)
        .map_err(|e| ApiError::internal(format!("failed to encode learner profile: {e}")))?;
    db.set_setting(SETTING_LEARNER_PROFILE, &value)?;
    Ok(profile)
}

/// Where a lesson may be filed, after snapping to the active syllabus' spelling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CanonicalCategory {
    pub subject: Option<String>,
    pub topic: Option<String>,
}

const CATEGORY_RULE: &str = "Category must come from the active syllabus, not the user's prompt.";

/// Library subjects the learner made that are real names (not echoes, not syllabus subjects).
fn custom_subjects<'a>(syllabus: Option<&Syllabus>, library: &'a [Subject]) -> Vec<&'a str> {
    library
        .iter()
        .map(|s| s.name.as_str())
        .filter(|name| !looks_like_prompt_echo(name))
        .filter(|name| syllabus.is_none_or(|syl| syl.find_subject(name).is_none()))
        .collect()
}

fn subject_choices(syllabus: Option<&Syllabus>, library: &[Subject]) -> String {
    let mut names: Vec<&str> = syllabus.map(Syllabus::subject_names).unwrap_or_default();
    names.extend(custom_subjects(syllabus, library).into_iter().take(20));
    format!("[{}]", names.join(", "))
}

/// Snaps a tool's `subject`/`topic` to the active syllabus, or refuses it with the fix.
///
/// 1. A syllabus subject or unit named exactly, in any case, or by an alias (`"AP Bio"`,
///    `"الفيزياء"`) becomes its canonical spelling; a unit given as the subject files under its
///    subject.
/// 2. A subject the learner already has in the library is accepted.
/// 3. Anything that reads like the learner's request (a question, a sentence, "help with", "my
///    ...") is refused, and so is a new subject outside an active syllabus. The error lists the
///    valid subjects so the tutor repairs the call on its next turn.
pub fn resolve_canonical_category(
    raw_subject: Option<&str>,
    raw_topic: Option<&str>,
    syllabus: Option<&Syllabus>,
    library: &[Subject],
) -> Result<CanonicalCategory, String> {
    let subject_in = raw_subject.map(str::trim).filter(|s| !s.is_empty());
    let topic_in = raw_topic.map(str::trim).filter(|s| !s.is_empty());
    let echo_error = || format!("{CATEGORY_RULE} Choose one of: {}", subject_choices(syllabus, library));

    let Some(syllabus) = syllabus else {
        // No active syllabus: any real name goes, a pasted request does not.
        if subject_in.into_iter().chain(topic_in).any(looks_like_prompt_echo) {
            return Err(echo_error());
        }
        return Ok(CanonicalCategory {
            subject: subject_in.map(str::to_string),
            topic: topic_in.map(str::to_string),
        });
    };

    let unit_of = |subject: &db::SyllabusSubject, raw: &str| -> Result<String, String> {
        if let Some(topic) = syllabus.find_topic(subject, raw) {
            return Ok(topic.name.clone());
        }
        if looks_like_prompt_echo(raw) {
            let units: Vec<&str> = subject.topics.iter().map(|t| t.name.as_str()).collect();
            return Err(format!(
                "{CATEGORY_RULE} The topic must be a {} unit, not the request. Choose one of: [{}]",
                subject.name,
                units.join(", ")
            ));
        }
        // A finer unit the syllabus does not list is fine under a syllabus subject.
        Ok(raw.to_string())
    };

    let Some(raw) = subject_in else {
        let Some(topic) = topic_in else {
            return Ok(CanonicalCategory::default());
        };
        if let Some((subject, unit)) = syllabus.find_topic_anywhere(topic) {
            return Ok(CanonicalCategory { subject: Some(subject.name.clone()), topic: Some(unit.name.clone()) });
        }
        if looks_like_prompt_echo(topic) {
            return Err(echo_error());
        }
        return Ok(CanonicalCategory { subject: None, topic: Some(topic.to_string()) });
    };

    if let Some(subject) = syllabus.find_subject(raw) {
        let topic = topic_in.map(|t| unit_of(subject, t)).transpose()?;
        return Ok(CanonicalCategory { subject: Some(subject.name.clone()), topic });
    }
    if let Some((subject, unit)) = syllabus.find_topic_anywhere(raw) {
        let topic = match topic_in {
            Some(t) => unit_of(subject, t)?,
            None => unit.name.clone(),
        };
        return Ok(CanonicalCategory { subject: Some(subject.name.clone()), topic: Some(topic) });
    }
    if looks_like_prompt_echo(raw) {
        return Err(echo_error());
    }
    let key = match_key(raw);
    if let Some(own) = custom_subjects(Some(syllabus), library).into_iter().find(|n| match_key(n) == key) {
        if topic_in.is_some_and(looks_like_prompt_echo) {
            return Err(format!("{CATEGORY_RULE} The topic must name a unit of {own}, not the request."));
        }
        return Ok(CanonicalCategory { subject: Some(own.to_string()), topic: topic_in.map(str::to_string) });
    }
    Err(format!(
        "{CATEGORY_RULE} '{raw}' is not a subject of the \"{}\" syllabus. Choose one of: {}, and put finer detail in `topic` or `tags`.",
        syllabus.name,
        subject_choices(Some(syllabus), library)
    ))
}

/// Returns true when `needle` appears in `haystack` on whole alphanumeric word boundaries.
fn contains_whole_phrase(haystack: &str, needle: &str) -> bool {
    let trimmed = needle.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(trimmed) {
        let idx = start + rel;
        let end = idx + trimmed.len();
        let left_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        start = idx + trimmed.chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// Best-effort canonical subject/topic classification for streamed `<stage>` boards (and omitted-subject
/// writes) so clear subject matches file into the learner's active syllabus or library instead of `Unfiled`,
/// while ambiguous or tied inputs stay `Unfiled` rather than misfiling.
fn infer_stage_category(
    title: &str,
    summary: &str,
    syllabus: Option<&Syllabus>,
    library: &[Subject],
) -> CanonicalCategory {
    let haystack = format!("{} {}", title, summary).to_lowercase();
    let tokens: std::collections::HashSet<&str> = haystack
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
        .collect();

    // 1. Unified score across active syllabus subjects, topics, and domain keywords so a single
    //    incidental word ("chemical" in an energy-transformation chain) never beats 5 Physics hits.
    const DOMAIN_HINTS: &[(&str, &str, &[&str])] = &[
        ("physics", "Physics", &["energy", "kinetic", "potential", "radio", "wave", "waves", "sound", "speaker", "microphone", "antenna", "frequency", "velocity", "acceleration", "force", "gravity", "circuit", "voltage", "current", "optics", "photon", "momentum", "heat", "thermal", "electromagnetic", "magnetic", "harmonic", "resonance", "electrical"]),
        ("chemistry", "Chemistry", &["molecule", "molecular", "atom", "atoms", "chemical", "reaction", "stoichiometry", "molar", "acid", "base", "organic", "alkane", "bond", "covalent", "ionic", "electron", "periodic", "oxidation", "enthalpy"]),
        ("mathematics", "Mathematics", &["equation", "equations", "linear", "algebra", "quadratic", "sine", "cosine", "tangent", "derivative", "integral", "calculus", "fourier", "matrix", "vector", "polynomial", "geometry", "triangle", "circle", "probability", "statistics", "combinatorics", "odds", "chance", "paradox", "binom", "pairs", "dice", "coin", "distribution", "variance", "theorem", "proof", "parity", "fraction", "slope", "graph", "volume", "sqrt", "spiral", "spirals", "golden", "angle", "phyllotaxis", "fibonacci", "paraboloid", "disks", "revolve", "revolution", "curve", "function"]),
        ("biology", "Biology", &["cell", "cells", "dna", "rna", "protein", "enzyme", "photosynthesis", "mitosis", "meiosis", "genetics", "evolution", "neuron", "organism", "ecosystem", "membrane", "metabolism"]),
        ("computer science", "Computer Science", &["algorithm", "recursion", "binary", "database", "kubernetes", "network", "protocol", "compiler", "memory", "cache", "pointer", "sorting", "complexity"]),
        ("history", "History", &["empire", "revolution", "treaty", "century", "dynasty", "colonial", "constitution", "war", "renaissance"]),
        ("economics", "Economics", &["inflation", "supply", "demand", "market", "interest", "gdp", "fiscal", "monetary", "elasticity"]),
    ];

    if let Some(syl) = syllabus {
        let mut best: Option<(usize, String, Option<String>)> = None;
        let mut second_score: usize = 0;
        for sub in &syl.subjects {
            let s_low = sub.name.to_lowercase();
            let mut sub_score: usize = if contains_whole_phrase(&haystack, &s_low) {
                12
            } else {
                0
            };
            for (domain, _, kws) in DOMAIN_HINTS {
                if s_low == *domain || contains_whole_phrase(&s_low, domain) {
                    sub_score += kws.iter().filter(|kw| tokens.contains(**kw)).count() * 4;
                }
            }

            let mut best_topic: Option<(usize, String)> = None;
            for topic in &sub.topics {
                let t_low = topic.name.to_lowercase();
                let t_score = if contains_whole_phrase(&haystack, &t_low) {
                    15 + t_low.len()
                } else {
                    t_low
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|w| w.len() >= 4 && tokens.contains(w))
                        .count()
                        * 3
                };
                if t_score > 0 && best_topic.as_ref().is_none_or(|b| t_score > b.0) {
                    best_topic = Some((t_score, topic.name.clone()));
                }
            }

            let total_score = sub_score + best_topic.as_ref().map_or(0, |(s, _)| *s);
            if total_score > 0 {
                if let Some((best_score, _, _)) = &best {
                    if total_score > *best_score {
                        second_score = *best_score;
                        best = Some((total_score, sub.name.clone(), best_topic.map(|(_, t)| t)));
                    } else if total_score > second_score {
                        second_score = total_score;
                    }
                } else {
                    best = Some((total_score, sub.name.clone(), best_topic.map(|(_, t)| t)));
                }
            }
        }
        // Require at least 2 domain signals (score >= 8) or an explicit subject/topic phrase,
        // and a strict lead over the runner-up so ties never misfile by table order.
        if let Some((score, subject, topic)) = best {
            if score >= 8 && score > second_score {
                return CanonicalCategory {
                    subject: Some(subject),
                    topic,
                };
            }
        }
    }

    // 2. Match existing library subjects/topics on whole word boundaries when no syllabus matched.
    let mut lib_best: Option<(usize, String, Option<String>)> = None;
    let mut lib_second: usize = 0;
    for sub in library {
        let s_low = sub.name.to_lowercase();
        let mut score = if contains_whole_phrase(&haystack, &s_low) {
            10 + s_low.len()
        } else {
            0
        };
        let mut matched_topic: Option<(usize, String)> = None;
        for topic in &sub.topics {
            let t_low = topic.name.to_lowercase();
            if contains_whole_phrase(&haystack, &t_low) {
                let t_score = 15 + t_low.len();
                if matched_topic.as_ref().is_none_or(|b| t_score > b.0) {
                    matched_topic = Some((t_score, topic.name.clone()));
                }
            }
        }
        score += matched_topic.as_ref().map_or(0, |(s, _)| *s);
        if score > 0 {
            if let Some((best_score, _, _)) = &lib_best {
                if score > *best_score {
                    lib_second = *best_score;
                    lib_best = Some((score, sub.name.clone(), matched_topic.map(|(_, t)| t)));
                } else if score > lib_second {
                    lib_second = score;
                }
            } else {
                lib_best = Some((score, sub.name.clone(), matched_topic.map(|(_, t)| t)));
            }
        }
    }
    if let Some((score, subject, topic)) = lib_best {
        if score > lib_second {
            return CanonicalCategory {
                subject: Some(subject),
                topic,
            };
        }
    }

    // 3. When no syllabus is active, classify into a clean canonical domain subject only on
    //    >= 2 distinct keyword hits with a strict unambiguous winner (never a single word or tie).
    if syllabus.is_none() {
        let mut best: Option<(usize, &str)> = None;
        let mut second: usize = 0;
        for (_, label, kws) in DOMAIN_HINTS {
            let hits = kws.iter().filter(|kw| tokens.contains(**kw)).count();
            if hits > 0 {
                if let Some((best_hits, _)) = best {
                    if hits > best_hits {
                        second = best_hits;
                        best = Some((hits, *label));
                    } else if hits > second {
                        second = hits;
                    }
                } else {
                    best = Some((hits, *label));
                }
            }
        }
        if let Some((hits, label)) = best {
            if hits >= 2 && hits > second {
                return CanonicalCategory {
                    subject: Some(label.to_string()),
                    topic: None,
                };
            }
        }
    }

    CanonicalCategory::default()
}

fn resolve_subject<'a>(tree: &'a [Subject], query: &str) -> Result<&'a Subject, TutorError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(TutorError::Rejected("subject cannot be empty".to_string()));
    }
    let slug = slugify(trimmed);
    if let Some(sub) = tree.iter().find(|s| s.id == trimmed) {
        return Ok(sub);
    }
    if let Some(sub) = tree
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(trimmed) || s.slug == trimmed || s.slug == slug)
    {
        return Ok(sub);
    }
    let available: Vec<&str> = tree.iter().map(|s| s.name.as_str()).collect();
    let hint = if available.is_empty() {
        "the library currently has no subjects".to_string()
    } else {
        format!("available subjects: [{}]", available.join(", "))
    };
    Err(TutorError::Rejected(format!(
        "Subject '{trimmed}' not found ({hint})."
    )))
}

fn resolve_topic<'a>(
    tree: &'a [Subject],
    subject_hint: Option<&str>,
    topic_query: &str,
) -> Result<(&'a Subject, &'a Topic), TutorError> {
    let trimmed = topic_query.trim();
    if trimmed.is_empty() {
        return Err(TutorError::Rejected("topic cannot be empty".to_string()));
    }
    let slug = slugify(trimmed);

    if let Some(sub_q) = subject_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let sub = resolve_subject(tree, sub_q)?;
        if let Some(topic) = sub.topics.iter().find(|t| t.id == trimmed) {
            return Ok((sub, topic));
        }
        if let Some(topic) = sub
            .topics
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(trimmed) || t.slug == trimmed || t.slug == slug)
        {
            return Ok((sub, topic));
        }
        let available: Vec<&str> = sub.topics.iter().map(|t| t.name.as_str()).collect();
        let hint = if available.is_empty() {
            format!("subject '{}' has no topics", sub.name)
        } else {
            format!("topics in '{}': [{}]", sub.name, available.join(", "))
        };
        return Err(TutorError::Rejected(format!(
            "Topic '{trimmed}' not found in '{}' ({hint}).",
            sub.name
        )));
    }

    // Exact ID match across all subjects (UUIDs are globally unique).
    for sub in tree {
        if let Some(topic) = sub.topics.iter().find(|t| t.id == trimmed) {
            return Ok((sub, topic));
        }
    }

    let matches: Vec<(&Subject, &Topic)> = tree
        .iter()
        .flat_map(|sub| {
            sub.topics
                .iter()
                .filter(|t| {
                    t.name.eq_ignore_ascii_case(trimmed) || t.slug == trimmed || t.slug == slug
                })
                .map(move |t| (sub, t))
        })
        .collect();

    match matches.as_slice() {
        [only] => Ok(*only),
        [] => Err(TutorError::Rejected(format!(
            "Topic '{trimmed}' not found in the library. Call organize_library with action='list' to inspect existing subjects and topics."
        ))),
        many => {
            let subs: Vec<&str> = many.iter().map(|(s, _)| s.name.as_str()).collect();
            Err(TutorError::Rejected(format!(
                "Topic '{trimmed}' exists in multiple subjects ([{}]); pass 'subject' to disambiguate.",
                subs.join(", ")
            )))
        }
    }
}

/// If `raw_subject` / `raw_topic` matches an existing library subject/topic by ID, slug, or name,
/// replace it with the canonical library name so `canonical_category` and `organize_explainer`
/// accept IDs and slugs seamlessly.
fn resolve_existing_library_names(
    tree: &[Subject],
    raw_subject: Option<String>,
    raw_topic: Option<String>,
) -> (Option<String>, Option<String>) {
    let matched_sub = raw_subject.as_deref().and_then(|q| {
        let trimmed = q.trim();
        let slug = slugify(trimmed);
        tree.iter().find(|s| {
            s.id == trimmed
                || s.slug == trimmed
                || s.slug == slug
                || s.name.eq_ignore_ascii_case(trimmed)
        })
    });
    let mut resolved_subject = matched_sub.map(|s| s.name.clone()).or(raw_subject);

    let resolved_topic = match raw_topic {
        None => None,
        Some(tq) => {
            let trimmed = tq.trim();
            let slug = slugify(trimmed);
            if let Some(sub) = matched_sub {
                sub.topics
                    .iter()
                    .find(|t| {
                        t.id == trimmed
                            || t.slug == trimmed
                            || t.slug == slug
                            || t.name.eq_ignore_ascii_case(trimmed)
                    })
                    .map(|t| t.name.clone())
                    .or(Some(tq))
            } else if let Some((sub, topic)) = tree
                .iter()
                .find_map(|s| s.topics.iter().find(|t| t.id == trimmed).map(|t| (s, t)))
            {
                if resolved_subject.is_none() {
                    resolved_subject = Some(sub.name.clone());
                }
                Some(topic.name.clone())
            } else {
                Some(tq)
            }
        }
    };

    (resolved_subject, resolved_topic)
}

fn map_db_err(err: db::DbError) -> TutorError {
    match err {
        db::DbError::NotFound(msg) | db::DbError::Conflict(msg) | db::DbError::InvalidInput(msg) => {
            TutorError::Rejected(msg)
        }
        other => TutorError::Host(other.to_string()),
    }
}

fn syllabus_outline(syllabus: &Syllabus) -> SyllabusOutline {
    let now = protocol::clock::now_secs();
    SyllabusOutline {
        name: syllabus.name.clone(),
        target_date: syllabus.target_date,
        days_remaining: syllabus
            .target_date
            .map(|ts| (ts - now).div_euclid(db::SECONDS_PER_DAY)),
        subjects: syllabus
            .subjects
            .iter()
            .map(|s| SyllabusOutlineSubject {
                name: s.name.clone(),
                topics: s.topics.iter().map(|t| t.name.clone()).collect(),
            })
            .collect(),
    }
}

/// Concrete [`TutorHost`] backed by [`AppState`] (`DidactumDb`, `BlobStore`, `ShowingRegistry`).
///
/// It keeps the learner who was active when it was made, so a turn never writes into a
/// learner who was switched to while it ran.
pub struct AppTutorHost {
    state: Arc<AppState>,
    profile: ActiveProfile,
    /// Conversation this turn belongs to, for loading/saving its lesson arc.
    conversation_id: Option<String>,
    /// The model and Deep Reasoning switch this turn runs with, for diagnostics.
    model: String,
    thinking: bool,
    /// Source `(attachment_id, page)` references in view when this turn began.
    source_refs: Vec<(String, i64)>,
    /// Short names of in-app MCP tools live on this external CLI turn (empty when off).
    external_mcp_tools: &'static [&'static str],
    /// Writes for a background build: nothing opens or waits to be shown.
    quiet: bool,
    /// The files of this turn, handed to a build it queues.
    turn_attachment_ids: Vec<String>,
    turn_attachments: Vec<ProcessedAttachment>,
    style: tutor::ChatStyle,
}

impl AppTutorHost {
    pub fn new(state: Arc<AppState>) -> Self {
        let profile = state.profiles.active();
        Self::for_profile(state, profile)
    }

    pub fn for_profile(state: Arc<AppState>, profile: ActiveProfile) -> Self {
        Self {
            state,
            profile,
            conversation_id: None,
            model: String::new(),
            thinking: false,
            source_refs: Vec::new(),
            external_mcp_tools: &[],
            quiet: false,
            turn_attachment_ids: Vec::new(),
            turn_attachments: Vec::new(),
            style: tutor::ChatStyle::default(),
        }
    }

    pub fn with_style(mut self, style: tutor::ChatStyle) -> Self {
        self.style = style;
        self
    }

    pub fn for_conversation(mut self, conversation_id: impl Into<String>) -> Self {
        self.conversation_id = Some(conversation_id.into());
        self
    }

    pub fn for_model(mut self, model: impl Into<String>, thinking: bool) -> Self {
        self.model = model.into();
        self.thinking = thinking;
        self
    }

    pub fn with_sources(mut self, source_refs: Vec<(String, i64)>) -> Self {
        self.source_refs = source_refs;
        self
    }

    pub fn with_external_mcp_tools(mut self, tools: &'static [&'static str]) -> Self {
        self.external_mcp_tools = tools;
        self
    }

    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }

    pub fn with_turn_attachments(
        mut self,
        ids: Vec<String>,
        attachments: Vec<ProcessedAttachment>,
    ) -> Self {
        self.turn_attachment_ids = ids;
        self.turn_attachments = attachments;
        self
    }

    /// Opens a written lesson for the learner and waits briefly for its render receipt.
    async fn reveal(&self, detail: &ExplainerDetail) -> Option<tutor::RenderReceipt> {
        if self.quiet {
            return None;
        }
        self.state
            .control
            .begin_render_watch(&detail.summary.id, detail.summary.current_version);
        self.state.announce_lesson(detail);
        self.maybe_await_render(&detail.summary.id, detail.summary.current_version)
            .await
    }

    fn link_sources_to_explainer(&self, explainer_id: &str) {
        for (attachment_id, page) in &self.source_refs {
            if let Err(err) = self
                .profile
                .db
                .link_source_explainer(attachment_id, *page, explainer_id)
            {
                tracing::warn!(
                    attachment_id = %attachment_id,
                    page = *page,
                    explainer_id = %explainer_id,
                    error = %err,
                    "could not link source page to explainer"
                );
            }
        }
    }

    /// The canonical (subject, topic) for a write tool, or the self-repair error.
    fn canonical_category(
        &self,
        subject: Option<String>,
        topic: Option<String>,
    ) -> Result<(Option<String>, Option<String>), TutorError> {
        if subject.is_none() && topic.is_none() {
            return Ok((None, None));
        }
        let host = |e: db::DbError| TutorError::Host(e.to_string());
        let syllabus = self.profile.db.active_syllabus().map_err(host)?;
        let library = self.profile.db.list_subjects_tree().map_err(host)?;
        let category =
            resolve_canonical_category(subject.as_deref(), topic.as_deref(), syllabus.as_ref(), &library)
                .map_err(TutorError::Rejected)?;
        Ok((category.subject, category.topic))
    }

    /// Resolves explicit `subject`/`topic` strictly, or falls back to syllabus/domain inference
    /// when the model omitted both so lessons/quizzes/flashcards never silently land in `Unfiled`.
    fn canonical_category_or_infer(
        &self,
        subject: Option<String>,
        topic: Option<String>,
        title: &str,
        summary: &str,
    ) -> Result<(Option<String>, Option<String>), TutorError> {
        if subject.is_some() || topic.is_some() {
            return self.canonical_category(subject, topic);
        }
        let host = |e: db::DbError| TutorError::Host(e.to_string());
        let syllabus = self.profile.db.active_syllabus().map_err(host)?;
        let library = self.profile.db.list_subjects_tree().map_err(host)?;
        let inferred = infer_stage_category(title, summary, syllabus.as_ref(), &library);
        Ok((inferred.subject, inferred.topic))
    }

    async fn maybe_await_render(
        &self,
        explainer_id: &str,
        version: i64,
    ) -> Option<tutor::RenderReceipt> {
        if !self.state.control.can_render() {
            return None;
        }
        self.state
            .control
            .await_render(explainer_id, version, std::time::Duration::from_millis(450))
            .await
    }

    /// What the newest lessons were made of, read from their saved pages.
    fn recent_formats(&self, recent: &[protocol::types::ExplainerSummary]) -> Vec<tutor::RecentFormat> {
        let mut lessons: Vec<_> =
            recent.iter().filter(|e| tutor::RecentFormat::varies(e.kind)).collect();
        // The list puts pinned lessons first, and studying one moves it up; neither makes it new.
        lessons.sort_by_key(|e| std::cmp::Reverse(e.created_at));
        lessons
            .into_iter()
            .take(tutor::MAX_RECENT_FORMATS)
            .filter_map(|e| {
                let page = self
                    .profile
                    .blobs
                    .read_explainer_file(&e.id, e.current_version, "index.html")
                    .ok()?;
                let html = String::from_utf8_lossy(&page.bytes);
                Some(tutor::RecentFormat::read(&e.title, e.kind, &html))
            })
            .collect()
    }
}

impl BuildQueue for AppTutorHost {
    fn enqueue(&self, mut req: BuildRequest) -> BoxFuture<'_, Result<BuildReceipt, String>> {
        Box::pin(async move {
            let conversation_id = self.conversation_id.as_deref().ok_or("No chat is open.")?;
            req.attachment_ids = self.turn_attachment_ids.clone();
            req.source_refs = self.source_refs.clone();
            self.state.builds.enqueue(
                &self.state,
                &self.profile,
                conversation_id,
                req,
                &self.turn_attachments,
            )
        })
    }

    fn cancel(&self, id: &str) -> BoxFuture<'_, Result<String, String>> {
        let id = id.to_string();
        Box::pin(async move {
            let missing = || format!("There is no build \"{id}\" in this chat.");
            let mine = self
                .profile
                .db
                .get_build(&id)
                .ok()
                .flatten()
                .is_some_and(|b| Some(b.conversation_id.as_str()) == self.conversation_id.as_deref());
            if !mine {
                return Err(missing());
            }
            let view = self
                .state
                .builds
                .cancel(&self.state, &self.profile, &id)
                .map_err(|e| e.message)?;
            match view.state {
                protocol::types::BuildState::Cancelled => Ok(view.title),
                _ => Err(format!("\"{}\" is already being saved.", view.title)),
            }
        })
    }

    fn open_and_untold(&self) -> BoxFuture<'_, Vec<BuildNote>> {
        Box::pin(async move {
            match self.conversation_id.as_deref() {
                Some(id) => self.state.builds.notes(&self.profile, id),
                None => Vec::new(),
            }
        })
    }
}

impl TutorHost for AppTutorHost {
    fn record_inference(&self, sample: InferenceSample) {
        self.state.bench.observe(&self.state, &self.model, &sample);
        self.state
            .telemetry
            .record_inference(&self.model, self.thinking, &sample);
    }

    fn record_turn_fault(&self, fault: TurnFault, turn_index: usize) {
        self.state.telemetry.record_turn_fault(fault, turn_index);
    }

    fn record_sanitizer(&self, tally: SanitizerTally) {
        self.state.telemetry.record_explainer(
            tally.kind,
            None,
            None,
            None,
            Some((tally.stripped, tally.rejected)),
        );
    }

    fn record_guard(&self, event: GuardBlockEvent) {
        self.state.telemetry.enqueue_guard(&self.model, event);
    }

    fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
        Box::pin(async move {
            let subjects = self
                .profile
                .db
                .list_subjects_tree()
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let recent_explainers = self
                .profile
                .db
                .list_explainers(&SearchQuery {
                    limit: Some(25),
                    ..Default::default()
                })
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let stats = self.profile.db.get_study_stats().ok();
            let syllabus = match self.profile.db.active_syllabus() {
                Ok(active) => active.as_ref().map(syllabus_outline),
                Err(err) => {
                    tracing::warn!(error = %err, "could not read the active syllabus");
                    None
                }
            };
            let active_misconceptions = match self.profile.db.list_open_misconceptions(None) {
                Ok(open) => open
                    .into_iter()
                    .map(|m| tutor::ActiveMisconception {
                        id: m.id,
                        concept: m.concept,
                        wrong_belief: m.wrong_belief,
                        correction: m.correction,
                        hits: m.hits,
                    })
                    .collect(),
                Err(err) => {
                    tracing::warn!(error = %err, "could not read open misconceptions");
                    Vec::new()
                }
            };
            let recent_formats = self.recent_formats(&recent_explainers);
            Ok(LibraryOutline {
                subjects,
                recent_explainers,
                stats,
                syllabus,
                active_misconceptions,
                recent_formats,
            })
        })
    }

    fn create_explainer(
        &self,
        req: CreateExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        Box::pin(async move {
            // `parse_create_explainer_args` already sanitized `req.html`.
            let (subject, topic) = self.canonical_category_or_infer(
                req.subject_name,
                req.topic_name,
                &req.title,
                &req.summary,
            )?;
            let detail = self
                .state
                .persist_new_lesson(
                    &self.profile.db,
                    &self.profile.blobs,
                    CreateExplainerInput {
                        title: req.title,
                        slug: Some(req.slug),
                        kind: req.kind,
                        difficulty: req.difficulty,
                        summary: req.summary,
                        subject,
                        topic,
                        tags: req.tags,
                        pinned: false,
                        html_body: req.html,
                        version_note: Some(req.version_note),
                        state: None,
                        store: None,
                    },
                    "explainer HTML",
                )
                .map_err(TutorError::Host)?;
            self.link_sources_to_explainer(&detail.summary.id);
            let rendered = self.reveal(&detail).await;

            Ok(ExplainerWriteResult {
                explainer_id: detail.summary.id,
                slug: detail.summary.slug,
                title: detail.summary.title,
                version: detail.summary.current_version,
                subject_name: detail.summary.subject_name,
                topic_name: detail.summary.topic_name,
                rerouted: None,
                rendered,
            })
        })
    }

    fn patch_explainer(
        &self,
        req: PatchExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        Box::pin(async move {
            // `parse_patch_explainer_args` already sanitized `req.html`.
            if req.difficulty.is_some() || req.tags.is_some() {
                self.profile
                    .db
                    .organize_explainer(
                        &req.explainer_id,
                        OrganizeExplainerInput {
                            difficulty: req.difficulty,
                            tags: req.tags,
                            ..Default::default()
                        },
                    )
                    .map_err(|e| TutorError::Host(e.to_string()))?;
            }

            let detail = self
                .state
                .persist_lesson_version(
                    &self.profile.db,
                    &self.profile.blobs,
                    &req.explainer_id,
                    &req.html,
                    crate::state::LessonVersionMeta {
                        note: &req.version_note,
                        title: req.title.as_deref(),
                        summary: req.summary.as_deref(),
                        what: "patched HTML",
                    },
                )
                .map_err(TutorError::Host)?;
            self.link_sources_to_explainer(&detail.summary.id);
            let rendered = self.reveal(&detail).await;

            Ok(ExplainerWriteResult {
                explainer_id: detail.summary.id,
                slug: detail.summary.slug,
                title: detail.summary.title,
                version: detail.summary.current_version,
                subject_name: detail.summary.subject_name,
                topic_name: detail.summary.topic_name,
                rerouted: None,
                rendered,
            })
        })
    }

    fn create_quiz(
        &self,
        req: CreateQuizRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        Box::pin(async move {
            let (subject, topic) = self.canonical_category_or_infer(
                req.subject_name,
                req.topic_name,
                &req.title,
                &req.summary,
            )?;
            // The parser ships sanitized HTML; only a host-side compile fallback needs a pass.
            let html = if req.html.trim().is_empty() {
                sanitize_explainer_html(&compile_quiz_html(
                    &req.title,
                    &req.summary,
                    req.difficulty,
                    &req.questions,
                    self.state.showings.locale(),
                ))
                .html
            } else {
                req.html
            };

            let detail = self
                .state
                .persist_new_lesson(
                    &self.profile.db,
                    &self.profile.blobs,
                    CreateExplainerInput {
                        title: req.title,
                        slug: Some(req.slug),
                        kind: ExplainerKind::Quiz,
                        difficulty: req.difficulty,
                        summary: req.summary,
                        subject,
                        topic,
                        tags: req.tags,
                        pinned: false,
                        html_body: html,
                        version_note: Some("Interactive mastery quiz".to_string()),
                        state: None,
                        store: None,
                    },
                    "quiz HTML",
                )
                .map_err(TutorError::Host)?;

            if let Some(parent_id) = req.source_explainer_id.as_deref() {
                if let Err(err) = self.profile.db.link_explainers(
                    parent_id,
                    &detail.summary.id,
                    LinkRelation::Related,
                ) {
                    tracing::warn!(
                        parent = %parent_id,
                        quiz = %detail.summary.id,
                        error = %err,
                        "could not link quiz to parent explainer"
                    );
                }
            }

            self.link_sources_to_explainer(&detail.summary.id);
            let rendered = self.reveal(&detail).await;

            Ok(ExplainerWriteResult {
                explainer_id: detail.summary.id,
                slug: detail.summary.slug,
                title: detail.summary.title,
                version: detail.summary.current_version,
                subject_name: detail.summary.subject_name,
                topic_name: detail.summary.topic_name,
                rerouted: None,
                rendered,
            })
        })
    }

    fn create_flashcards(
        &self,
        req: CreateFlashcardsRequest,
    ) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> {
        Box::pin(async move {
            let new_cards: Vec<NewFlashcard> = req
                .cards
                .iter()
                .map(|c| NewFlashcard {
                    front: c.front.clone(),
                    back: c.back.clone(),
                    hint: c.hint.clone(),
                })
                .collect();

            let (explainer_id, slug, version, deck_created, title) =
                if let Some(target_id) = req.explainer_id.as_deref() {
                    let detail = self
                        .profile
                        .db
                        .get_explainer(target_id)
                        .map_err(|e| TutorError::Host(e.to_string()))?;
                    (
                        detail.summary.id,
                        Some(detail.summary.slug),
                        Some(detail.summary.current_version),
                        false,
                        detail.summary.title,
                    )
                } else {
                    let title = req
                        .title
                        .clone()
                        .unwrap_or_else(|| "Flashcards Study Deck".to_string());
                    let summary = format!(
                        "Spaced-repetition deck with {} active-recall cards.",
                        req.cards.len()
                    );
                    let (subject, topic) = self.canonical_category_or_infer(
                        req.subject_name,
                        req.topic_name,
                        &title,
                        &summary,
                    )?;
                    let html = req.deck_html.unwrap_or_else(|| {
                        sanitize_explainer_html(&compile_flashcards_html(
                            &title,
                            &req.cards,
                            self.state.showings.locale(),
                        ))
                        .html
                    });

                    let detail = self
                        .state
                        .persist_new_lesson(
                            &self.profile.db,
                            &self.profile.blobs,
                            CreateExplainerInput {
                                title,
                                slug: req.slug,
                                kind: ExplainerKind::Flashcards,
                                difficulty: protocol::Difficulty::Intermediate,
                                summary,
                                subject,
                                topic,
                                tags: req.tags,
                                pinned: false,
                                html_body: html,
                                version_note: Some("Flashcard study deck".to_string()),
                                state: None,
                                store: None,
                            },
                            "flashcard deck HTML",
                        )
                        .map_err(TutorError::Host)?;

                    (
                        detail.summary.id,
                        Some(detail.summary.slug),
                        Some(detail.summary.current_version),
                        true,
                        detail.summary.title,
                    )
                };

            let inserted = self
                .profile
                .db
                .add_flashcards(&explainer_id, new_cards)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.link_sources_to_explainer(&explainer_id);
            if !self.quiet {
                self.state.emit(AppEvent::LibraryChanged(LibraryChangedPayload {
                    explainer_id: Some(explainer_id.clone()),
                    slug: slug.clone(),
                    version,
                    cast_recap: false,
                    fresh: true,
                    title: Some(title),
                    kind: Some("flashcards".into()),
                    conversation_id: None,
                    build_id: None,
                }));
            }

            Ok(FlashcardsWriteResult {
                explainer_id,
                slug,
                version,
                card_ids: inserted.into_iter().map(|c| c.id).collect(),
                deck_created,
            })
        })
    }

    fn organize_library(
        &self,
        req: OrganizeLibraryRequest,
    ) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> {
        Box::pin(async move {
            match req.action {
                OrganizeLibraryAction::List => {
                    let tree = self
                        .profile
                        .db
                        .list_subjects_tree()
                        .map_err(map_db_err)?;
                    let explainers = self
                        .profile
                        .db
                        .list_explainers(&SearchQuery {
                            subject: req.subject_name,
                            topic: req.topic_name,
                            kind: req.kind,
                            limit: Some(100),
                            ..Default::default()
                        })
                        .map_err(map_db_err)?;

                    let subjects = tree
                        .into_iter()
                        .map(|s| LibrarySubjectEntry {
                            id: s.id,
                            slug: s.slug,
                            name: s.name,
                            color: s.color,
                            icon: s.icon,
                            item_count: s.explainer_count,
                            topics: s
                                .topics
                                .into_iter()
                                .map(|t| LibraryTopicEntry {
                                    id: t.id,
                                    slug: t.slug,
                                    name: t.name,
                                    item_count: t.explainer_count,
                                })
                                .collect(),
                        })
                        .collect();

                    let items = explainers
                        .into_iter()
                        .map(|e| LibraryItemEntry {
                            id: e.id,
                            slug: e.slug,
                            title: e.title,
                            kind: e.kind,
                            difficulty: e.difficulty,
                            subject_name: e.subject_name,
                            topic_name: e.topic_name,
                            tags: e.tags,
                            pinned: e.pinned,
                            mastery_score: e.mastery_score,
                        })
                        .collect();

                    Ok(OrganizeLibraryResult::List { subjects, items })
                }
                OrganizeLibraryAction::UpdateItem => {
                    let explainer_id = req.explainer_id.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'explainer_id' for action 'update_item'"
                                .to_string(),
                        )
                    })?;

                    let clear_subject = matches!(req.subject_name.as_deref(), Some(""));
                    let clear_topic = matches!(req.topic_name.as_deref(), Some(""));
                    let raw_subject = req.subject_name.filter(|s| !s.is_empty());
                    let raw_topic = req.topic_name.filter(|s| !s.is_empty());

                    let (subject, topic) = if raw_subject.is_some() || raw_topic.is_some() {
                        let tree = self
                            .profile
                            .db
                            .list_subjects_tree()
                            .map_err(map_db_err)?;
                        let (res_sub, res_top) =
                            resolve_existing_library_names(&tree, raw_subject, raw_topic);
                        self.canonical_category(res_sub, res_top)?
                    } else {
                        (None, None)
                    };

                    if let Some(ref sub) = subject {
                        if req.subject_color.is_some() || req.subject_icon.is_some() {
                            self.profile
                                .db
                                .upsert_subject(
                                    sub,
                                    req.subject_color.as_deref(),
                                    req.subject_icon.as_deref(),
                                    None,
                                )
                                .map_err(map_db_err)?;
                        }
                    }

                    let subject_input = if clear_subject {
                        Some(None)
                    } else {
                        subject.map(Some)
                    };
                    let topic_input = if clear_topic {
                        Some(None)
                    } else {
                        topic.map(Some)
                    };

                    let detail = self
                        .profile
                        .db
                        .organize_explainer(
                            explainer_id,
                            OrganizeExplainerInput {
                                subject: subject_input,
                                topic: topic_input,
                                kind: req.kind,
                                difficulty: req.difficulty,
                                tags: req.tags,
                                pinned: req.pinned,
                                title: req.title,
                                summary: req.summary,
                            },
                        )
                        .map_err(map_db_err)?;

                    self.state.emit(AppEvent::library_changed(
                        Some(detail.summary.id.clone()),
                        Some(detail.summary.slug.clone()),
                        Some(detail.summary.current_version),
                    ));

                    Ok(OrganizeLibraryResult::UpdateItem {
                        explainer_id: detail.summary.id,
                        title: detail.summary.title,
                        kind: detail.summary.kind,
                        difficulty: detail.summary.difficulty,
                        subject_id: detail.summary.subject_id,
                        subject_name: detail.summary.subject_name,
                        topic_id: detail.summary.topic_id,
                        topic_name: detail.summary.topic_name,
                        tags: detail.summary.tags,
                        pinned: detail.summary.pinned,
                    })
                }
                OrganizeLibraryAction::DeleteItem => {
                    let explainer_id = req.explainer_id.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'explainer_id' for action 'delete_item'"
                                .to_string(),
                        )
                    })?;

                    let detail = self
                        .profile
                        .db
                        .get_explainer(explainer_id)
                        .map_err(map_db_err)?;
                    let deleted_id = detail.summary.id;
                    let deleted_title = detail.summary.title;

                    self.state.revoke_showings(&deleted_id);
                    self.state.cast.unpublish_study(&deleted_id);
                    self.profile
                        .db
                        .delete_explainer(&deleted_id)
                        .map_err(map_db_err)?;
                    let _ = self.profile.blobs.trash_explainer(&deleted_id);

                    self.state.emit(AppEvent::library_changed(None, None, None));

                    Ok(OrganizeLibraryResult::DeleteItem {
                        deleted_id,
                        deleted_title,
                    })
                }
                OrganizeLibraryAction::CreateSubject => {
                    let subject_name = req.subject_name.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'subject' for action 'create_subject'"
                                .to_string(),
                        )
                    })?;

                    let sub = self
                        .profile
                        .db
                        .upsert_subject(
                            subject_name,
                            req.subject_color.as_deref(),
                            req.subject_icon.as_deref(),
                            None,
                        )
                        .map_err(map_db_err)?;

                    let (topic_id, topic_name) = match req
                        .topic_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(top_name) => {
                            let top = self
                                .profile
                                .db
                                .upsert_topic(&sub.id, top_name, None)
                                .map_err(map_db_err)?;
                            (Some(top.id), Some(top.name))
                        }
                        None => (None, None),
                    };

                    self.state.emit(AppEvent::library_changed(None, None, None));

                    Ok(OrganizeLibraryResult::CreateSubject {
                        subject_id: sub.id,
                        subject_name: sub.name,
                        topic_id,
                        topic_name,
                    })
                }
                OrganizeLibraryAction::RenameSubject => {
                    let subject_query = req.subject_name.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'subject' for action 'rename_subject'"
                                .to_string(),
                        )
                    })?;
                    let new_name = req.new_name.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'new_name' for action 'rename_subject'"
                                .to_string(),
                        )
                    })?;

                    let tree = self
                        .profile
                        .db
                        .list_subjects_tree()
                        .map_err(map_db_err)?;
                    let sub = resolve_subject(&tree, subject_query)?;
                    let old_name = sub.name.clone();
                    let updated = self
                        .profile
                        .db
                        .rename_subject(&sub.id, new_name)
                        .map_err(map_db_err)?;

                    self.state.emit(AppEvent::library_changed(None, None, None));

                    Ok(OrganizeLibraryResult::RenameSubject {
                        subject_id: updated.id,
                        old_name,
                        name: updated.name,
                    })
                }
                OrganizeLibraryAction::DeleteSubject => {
                    let subject_query = req.subject_name.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'subject' for action 'delete_subject'"
                                .to_string(),
                        )
                    })?;

                    let tree = self
                        .profile
                        .db
                        .list_subjects_tree()
                        .map_err(map_db_err)?;
                    let sub = resolve_subject(&tree, subject_query)?;
                    let subject_id = sub.id.clone();
                    let name = sub.name.clone();

                    self.profile
                        .db
                        .delete_subject(&subject_id)
                        .map_err(map_db_err)?;

                    self.state.emit(AppEvent::library_changed(None, None, None));

                    Ok(OrganizeLibraryResult::DeleteSubject {
                        subject_id,
                        name,
                        deleted: true,
                    })
                }
                OrganizeLibraryAction::RenameTopic => {
                    let topic_query = req.topic_name.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'topic' for action 'rename_topic'"
                                .to_string(),
                        )
                    })?;
                    let new_name = req.new_name.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'new_name' for action 'rename_topic'"
                                .to_string(),
                        )
                    })?;

                    let tree = self
                        .profile
                        .db
                        .list_subjects_tree()
                        .map_err(map_db_err)?;
                    let (sub, topic) =
                        resolve_topic(&tree, req.subject_name.as_deref(), topic_query)?;
                    let subject_id = sub.id.clone();
                    let subject_name = sub.name.clone();
                    let old_name = topic.name.clone();

                    let updated = self
                        .profile
                        .db
                        .rename_topic(&topic.id, new_name)
                        .map_err(map_db_err)?;

                    self.state.emit(AppEvent::library_changed(None, None, None));

                    Ok(OrganizeLibraryResult::RenameTopic {
                        topic_id: updated.id,
                        subject_id,
                        subject_name,
                        old_name,
                        name: updated.name,
                    })
                }
                OrganizeLibraryAction::DeleteTopic => {
                    let topic_query = req.topic_name.as_deref().ok_or_else(|| {
                        TutorError::Rejected(
                            "missing required field 'topic' for action 'delete_topic'"
                                .to_string(),
                        )
                    })?;

                    let tree = self
                        .profile
                        .db
                        .list_subjects_tree()
                        .map_err(map_db_err)?;
                    let (sub, topic) =
                        resolve_topic(&tree, req.subject_name.as_deref(), topic_query)?;
                    let topic_id = topic.id.clone();
                    let subject_id = sub.id.clone();
                    let subject_name = sub.name.clone();
                    let name = topic.name.clone();

                    self.profile
                        .db
                        .delete_topic(&topic_id)
                        .map_err(map_db_err)?;

                    self.state.emit(AppEvent::library_changed(None, None, None));

                    Ok(OrganizeLibraryResult::DeleteTopic {
                        topic_id,
                        subject_id,
                        subject_name,
                        name,
                        deleted: true,
                    })
                }
            }
        })
    }

    fn link_concepts(
        &self,
        req: LinkConceptsRequest,
    ) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> {
        Box::pin(async move {
            let link = self
                .profile
                .db
                .link_explainers(&req.source_id, &req.target_id, req.relation)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.state.emit(AppEvent::library_changed(
                Some(link.source_id.clone()),
                None,
                None,
            ));

            Ok(LinkConceptsResult {
                source_id: link.source_id,
                target_id: link.target_id,
                relation: link.relation,
            })
        })
    }

    fn search_library(&self, query: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> {
        Box::pin(async move {
            self.profile
                .db
                .search(&query)
                .map_err(|e| TutorError::Host(e.to_string()))
        })
    }

    fn get_explainer(
        &self,
        explainer_id: &str,
    ) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> {
        let id_owned = explainer_id.to_string();
        Box::pin(async move {
            let detail = self
                .profile
                .db
                .get_explainer(&id_owned)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            let blob = self
                .profile
                .blobs
                .read_explainer_file(
                    &detail.summary.id,
                    detail.summary.current_version,
                    "index.html",
                )
                .map_err(|e| TutorError::Host(format!("failed to read explainer HTML: {e}")))?;

            let html = String::from_utf8_lossy(&blob.bytes).into_owned();
            Ok(ExplainerReadResult { detail, html })
        })
    }

    fn read_conversation<'a>(
        &'a self,
        conversation_id: &'a str,
        around_message_id: Option<&'a str>,
        window: usize,
    ) -> BoxFuture<'a, Result<ConversationWindow, TutorError>> {
        Box::pin(async move {
            self.profile
                .db
                .read_conversation_window(conversation_id, around_message_id, window)
                .map_err(|e| TutorError::Host(e.to_string()))
        })
    }

    fn search_conversations<'a>(
        &'a self,
        query: Option<&'a str>,
        explainer_id: Option<&'a str>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ConversationMatch>, TutorError>> {
        Box::pin(async move {
            // The chat being answered is already in context and would match its own question.
            let mut found = self
                .profile
                .db
                .search_conversations(query, explainer_id, limit.saturating_add(1))
                .map_err(|e| TutorError::Host(e.to_string()))?;
            found.retain(|m| Some(m.conversation_id.as_str()) != self.conversation_id.as_deref());
            found.truncate(limit.max(1));
            Ok(found)
        })
    }

    fn log_mastery(
        &self,
        req: LogMasteryRequest,
    ) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> {
        Box::pin(async move {
            let score = self
                .profile
                .db
                .log_mastery(&req.explainer_id, req.mastery_score)
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let mut misconceptions_recorded = 0usize;
            for note in &req.misconceptions {
                self.profile
                    .db
                    .record_misconception(&req.explainer_id, &note.concept, &note.wrong_belief, &note.correction)
                    .map_err(|e| TutorError::Host(e.to_string()))?;
                misconceptions_recorded += 1;
            }
            let misconceptions_resolved = self
                .profile
                .db
                .resolve_misconceptions_for(&req.explainer_id, &req.resolved_misconceptions)
                .map_err(|e| TutorError::Host(e.to_string()))?;
            let detail = self
                .profile
                .db
                .get_explainer(&req.explainer_id)
                .map_err(|e| TutorError::Host(e.to_string()))?;

            self.state.emit(AppEvent::library_changed(
                Some(detail.summary.id.clone()),
                Some(detail.summary.slug),
                Some(detail.summary.current_version),
            ));

            Ok(LogMasteryResult {
                explainer_id: detail.summary.id,
                mastery_score: score,
                misconceptions_recorded,
                misconceptions_resolved,
            })
        })
    }

    fn get_learner_profile(&self) -> BoxFuture<'_, Result<Option<LearnerProfile>, String>> {
        Box::pin(async move { Ok(Some(crate::steward::effective_profile(&self.profile.db))) })
    }

    fn save_learner_profile(
        &self,
        req: SaveLearnerProfileRequest,
    ) -> BoxFuture<'_, Result<LearnerProfile, String>> {
        Box::pin(async move {
            let exam_date = req.exam_date.clone();
            let base = load_learner_profile(&self.profile.db);
            let saved = store_learner_profile(&self.profile.db, req.apply_to(base))
                .map_err(|e| e.to_string())?;
            if let Some(raw_date) = exam_date {
                let parsed = db::parse_target_date(&raw_date).map_err(|e| e.to_string())?;
                self.profile
                    .db
                    .set_active_syllabus_target_date(parsed)
                    .map_err(|e| e.to_string())?;
                self.state.emit(AppEvent::library_changed(None, None, None));
            }
            self.state.set_learner_language(&saved.language);
            Ok(saved)
        })
    }

    fn skill_registry(&self) -> tutor::SkillRegistry {
        let hot_dir = self.state.hot_updates.active_skills_dir();
        let kiosk_active = self.state.kiosk.is_active();
        tutor::SkillRegistry::load_layered(hot_dir.as_deref(), true, kiosk_active)
    }

    fn save_stage_session(
        &self,
        req: SaveStageSessionRequest,
    ) -> BoxFuture<'_, Result<Option<ExplainerWriteResult>, TutorError>> {
        Box::pin(async move {
            // Single-file persistence inside existing `explainers/<id>/v<n>/index.html`
            // (source script + delta log + transcript — zero sidecar files).
            let infer_new_category = || {
                let syl = self.profile.db.active_syllabus().ok().flatten();
                let lib = self.profile.db.list_subjects_tree().unwrap_or_default();
                infer_stage_category(&req.title, &req.summary, syl.as_ref(), &lib)
            };
            let note = format!("Live stage update ({})", req.stage_id);
            let detail = if let Some(target) = req.edit_target.as_deref() {
                let existing_stage = self.profile.db.get_explainer(target).ok().filter(|existing| {
                    // Only overwrite an existing explainer when it is actually a Stage lesson;
                    // never clobber or rename a Study Kit lesson into "Live Stage" (Defect E).
                    self.profile
                        .blobs
                        .read_explainer_file(
                            &existing.summary.id,
                            existing.summary.current_version,
                            "index.html",
                        )
                        .ok()
                        .and_then(|blob| String::from_utf8(blob.bytes).ok())
                        .and_then(|html| stage::page::extract_stage_source(&html))
                        .is_some()
                });
                if let Some(existing) = existing_stage {
                    self.state
                        .persist_lesson_version(
                            &self.profile.db,
                            &self.profile.blobs,
                            &existing.summary.id,
                            &req.html,
                            crate::state::LessonVersionMeta {
                                note: &note,
                                title: Some(&req.title),
                                summary: (!req.summary.trim().is_empty())
                                    .then_some(req.summary.as_str()),
                                what: "stage HTML",
                            },
                        )
                        .map_err(TutorError::Host)?
                } else {
                    let inferred = infer_new_category();
                    let slug = if self.profile.db.get_explainer(target).is_ok() {
                        stage_session_slug(&req.title, &req.stage_id)
                    } else {
                        slugify(target)
                    };
                    self.state
                        .persist_new_lesson(
                            &self.profile.db,
                            &self.profile.blobs,
                            CreateExplainerInput {
                                title: req.title.clone(),
                                slug: Some(slug),
                                kind: ExplainerKind::Board,
                                difficulty: protocol::Difficulty::Intermediate,
                                summary: req.summary.clone(),
                                subject: inferred.subject,
                                topic: inferred.topic,
                                tags: vec!["stage".to_string()],
                                pinned: false,
                                html_body: req.html,
                                version_note: Some(note),
                                state: None,
                                store: None,
                            },
                            "stage HTML",
                        )
                        .map_err(TutorError::Host)?
                }
            } else {
                let inferred = infer_new_category();
                let slug = stage_session_slug(&req.title, &req.stage_id);
                self.state
                    .persist_new_lesson(
                        &self.profile.db,
                        &self.profile.blobs,
                        CreateExplainerInput {
                            title: req.title.clone(),
                            slug: Some(slug),
                            kind: ExplainerKind::Board,
                            difficulty: protocol::Difficulty::Intermediate,
                            summary: req.summary.clone(),
                            subject: inferred.subject,
                            topic: inferred.topic,
                            tags: vec!["stage".to_string()],
                            pinned: false,
                            html_body: req.html,
                            version_note: Some("Streamed stage board".to_string()),
                            state: None,
                            store: None,
                        },
                        "stage HTML",
                    )
                    .map_err(TutorError::Host)?
            };
            if !self.quiet {
                self.state.announce_lesson(&detail);
            }
            Ok(Some(ExplainerWriteResult {
                explainer_id: detail.summary.id,
                slug: detail.summary.slug,
                title: detail.summary.title,
                version: detail.summary.current_version,
                subject_name: detail.summary.subject_name,
                topic_name: detail.summary.topic_name,
                rerouted: None,
                rendered: None,
            }))
        })
    }

    fn external_mcp_tools(&self) -> &'static [&'static str] {
        self.external_mcp_tools
    }

    fn chat_style(&self) -> tutor::ChatStyle {
        self.style.clone()
    }

    fn builds(&self) -> Option<&dyn BuildQueue> {
        // The builder writes lessons. Elsewhere a chat writes its own documents.
        (self.conversation_id.is_some() && !self.quiet && protocol::product::has_mode("study")).then_some(self as &dyn BuildQueue)
    }

    fn load_arc(&self) -> BoxFuture<'_, Option<tutor::Arc>> {
        let Some(conv_id) = self.conversation_id.clone() else {
            return Box::pin(async { None });
        };
        let db = self.profile.db.clone();
        Box::pin(async move {
            db.get_conversation_arc(&conv_id)
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str::<tutor::Arc>(&raw).ok())
        })
    }

    fn save_arc(&self, arc: &tutor::Arc) -> BoxFuture<'_, ()> {
        let Some(conv_id) = self.conversation_id.clone() else {
            return Box::pin(async {});
        };
        let db = self.profile.db.clone();
        let serialized = serde_json::to_string(arc).ok();
        Box::pin(async move {
            if let Some(raw) = serialized {
                if let Err(err) = db.set_conversation_arc(&conv_id, Some(&raw)) {
                    tracing::warn!(
                        conversation_id = %conv_id,
                        error = %err,
                        "could not persist conversation arc"
                    );
                }
            }
        })
    }

    fn judge_write(
        &self,
        update_target: Option<&str>,
        kind: ExplainerKind,
        title: Option<&str>,
        html: &str,
    ) -> BoxFuture<'_, tutor::WriteCheckVerdict> {
        let target_owned = update_target.map(str::to_string);
        let title_owned = title.map(str::to_string);
        let html_owned = html.to_string();
        let db = self.profile.db.clone();
        let conv_id = self.conversation_id.clone();
        Box::pin(async move {
            let intent = match target_owned.as_deref() {
                Some(explainer_id) => db::WriteIntent::Update { explainer_id },
                None => db::WriteIntent::New,
            };
            let draft = db::Draft {
                kind,
                title: title_owned.as_deref(),
                html: &html_owned,
            };
            match db.judge_write(conv_id.as_deref(), intent, &draft) {
                Ok(db::WriteVerdict::AsAsked) => tutor::WriteCheckVerdict::AsAsked,
                Ok(db::WriteVerdict::SaveAsNew { instead_of_title }) => {
                    tutor::WriteCheckVerdict::SaveAsNew { instead_of_title }
                }
                Ok(db::WriteVerdict::SaveAsUpdate { explainer_id, title }) => {
                    tutor::WriteCheckVerdict::SaveAsUpdate { explainer_id, title }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "judge_write failed; proceeding as asked");
                    tutor::WriteCheckVerdict::AsAsked
                }
            }
        })
    }

    fn show(
        &self,
        req: tutor::ShowRequest,
    ) -> BoxFuture<'_, Result<tutor::ShowResult, String>> {
        Box::pin(async move {
            let ctrl_req = crate::control::ShowRequest {
                artifact: req.artifact,
                version: None,
                slide: req.slide,
                view: req.view,
                point: req.point,
                conversation: None,
                source: None,
            };
            let app = self.state.control.app_handle();
            let res = self
                .state
                .control
                .show(&self.state, app.as_ref(), crate::control::Level::Tutor, ctrl_req)
                .await?;
            let state =
                crate::control::format_state_line(&self.state, crate::control::Level::Tutor);
            Ok(tutor::ShowResult {
                state,
                outcome: res.outcome,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard() -> Syllabus {
        Syllabus {
            id: "std".into(),
            name: db::STANDARD_SYLLABUS_NAME.into(),
            is_active: true,
            is_builtin: true,
            created_at: 0,
            target_date: None,
            subjects: db::standard_syllabus(),
        }
    }

    fn library(names: &[&str]) -> Vec<Subject> {
        names
            .iter()
            .map(|name| Subject {
                id: name.to_string(),
                slug: name.to_lowercase(),
                name: name.to_string(),
                color: "#F7D16C".into(),
                icon: "book".into(),
                sort_order: 0,
                explainer_count: 1,
                topics: Vec::new(),
            })
            .collect()
    }

    fn resolve(subject: Option<&str>, topic: Option<&str>, lib: &[Subject]) -> Result<(Option<String>, Option<String>), String> {
        resolve_canonical_category(subject, topic, Some(&standard()), lib).map(|c| (c.subject, c.topic))
    }

    fn filed(subject: &str, topic: Option<&str>) -> Result<(Option<String>, Option<String>), String> {
        Ok((Some(subject.to_string()), topic.map(str::to_string)))
    }

    #[test]
    fn aliases_and_other_languages_snap_to_the_canonical_spelling() {
        assert_eq!(resolve(Some("AP Bio"), Some("mitosis"), &[]), filed("Biology", Some("Cell Biology")));
        assert_eq!(resolve(Some("الفيزياء"), Some("light"), &[]), filed("Physics", Some("Optics & Waves")));
        assert_eq!(resolve(Some("physics"), Some("optics and waves"), &[]), filed("Physics", Some("Optics & Waves")));
        assert_eq!(resolve(Some("Algebra"), None, &[]), filed("Mathematics", Some("Algebra")), "a unit given as the subject");
        assert_eq!(resolve(None, Some("Calculus"), &[]), filed("Mathematics", Some("Calculus")));
        assert_eq!(resolve(Some("Biology"), Some("Lab safety"), &[]), filed("Biology", Some("Lab safety")), "finer units are fine");
        assert_eq!(resolve(None, None, &[]), Ok((None, None)));
    }

    #[test]
    fn prompt_echoes_are_refused_with_the_valid_subjects_to_choose_from() {
        for (subject, topic) in [
            (Some("Explain why the sky is blue?"), None),
            (Some("Help me with my algebra homework"), None),
            (Some("Physics"), Some("Why is the sky blue")),
            (None, Some("help with my essay")),
        ] {
            let err = resolve(subject, topic, &[]).expect_err("an echo must not be filed");
            assert!(err.starts_with("Category must come from the active syllabus, not the user's prompt."), "{err}");
            assert!(err.contains("Choose one of: ["), "{err}");
        }
        let err = resolve(Some("Explain why the sky is blue?"), None, &[]).unwrap_err();
        assert!(err.contains("[Mathematics, Physics, Chemistry, Biology,"), "{err}");
        let err = resolve(Some("Physics"), Some("Why is the sky blue"), &[]).unwrap_err();
        assert!(err.contains("Optics & Waves"), "a topic error lists the subject's units: {err}");
    }

    #[test]
    fn the_learners_own_subjects_pass_and_invented_ones_do_not() {
        let lib = library(&["Cooking", "Why is the sky blue"]);
        assert_eq!(resolve(Some("cooking"), Some("Knife skills"), &lib), filed("Cooking", Some("Knife skills")));
        let err = resolve(Some("Quantum Basketweaving"), None, &lib).unwrap_err();
        assert!(err.contains("'Quantum Basketweaving' is not a subject"), "{err}");
        assert!(err.contains("Health & Medicine, Cooking]"), "custom subjects are offered too: {err}");
        assert!(!err.contains("Why is the sky blue"), "an old echo folder is never offered: {err}");
        assert!(resolve(Some("Why is the sky blue"), None, &lib).is_err(), "an existing echo folder is still refused");
    }

    #[test]
    fn with_the_syllabus_switched_off_only_echoes_are_refused() {
        let off = |s: &str| resolve_canonical_category(Some(s), None, None, &[]);
        assert_eq!(off("Quantum Basketweaving").unwrap().subject.as_deref(), Some("Quantum Basketweaving"));
        assert!(off("how to bake bread").is_err());
    }

    #[test]
    fn stage_session_slug_handles_non_ascii_stage_ids_without_panicking() {
        // Defect #6: 12-byte slice into "日本語ab学習" panicked mid-codepoint.
        let slug = stage_session_slug("Orbit", "日本語ab学習");
        assert!(!slug.is_empty());
        assert!(slug.starts_with("orbit"));
        let long_non_ascii = stage_session_slug("波", "日本語学習テスト検証用の長い識別子");
        assert!(!long_non_ascii.is_empty());
    }

    #[test]
    fn allow_stage_pulse_enforces_semantic_allowlist_and_cooldown() {
        use std::sync::atomic::AtomicU64;

        // Isolated limiter tests every boundary of the >= 40 ms cooldown and allowlist.
        let slot = AtomicU64::new(0);
        assert_eq!(allow_stage_pulse_with(&slot, "tick", 10_000), Some("tick"));
        assert_eq!(
            allow_stage_pulse_with(&slot, "snap", 10_000 + STAGE_PULSE_MIN_INTERVAL_MS - 1),
            None,
            "pulse within cooldown must be rejected"
        );
        assert_eq!(
            allow_stage_pulse_with(&slot, "DETENT", 10_000 + STAGE_PULSE_MIN_INTERVAL_MS),
            Some("detent"),
            "pulse at exact cooldown boundary must succeed"
        );
        assert_eq!(
            allow_stage_pulse_with(&slot, "raw_vibrate_500ms", 20_000),
            None,
            "non-semantic pulse kind must be rejected"
        );

        // Also guard the public `allow_stage_pulse` entrypoint directly under test lock and reset
        // afterwards so parallel tests (`stage_rpc_and_stage_pulse_dispatch_cleanly_end_to_end`)
        // never observe a stale future timestamp in the shared static limiter (Mutant #9).
        let _guard = STAGE_PULSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_stage_pulse_limiter();
        let base = 50_000;
        assert_eq!(allow_stage_pulse("heavy", base), Some("heavy"));
        assert_eq!(allow_stage_pulse("sticky", base + 10), None);
        assert_eq!(allow_stage_pulse("sticky", base + STAGE_PULSE_MIN_INTERVAL_MS), Some("sticky"));
        assert_eq!(allow_stage_pulse("invalid", base + 1000), None);
        reset_stage_pulse_limiter();
    }

    #[tokio::test]
    async fn save_stage_session_does_not_overwrite_non_stage_kit_lesson() {
        // Defect E: `<stage edit:kit_id>` targeting a Study Kit lesson must leave the kit lesson
        // untouched at v1 with its original title and HTML, creating a new stage lesson instead.
        let dir = std::env::temp_dir().join(format!(
            "didactum-stage-kit-guard-{}",
            uuid::Uuid::new_v4()
        ));
        let state = Arc::new(
            AppState::init(crate::state::AppStateConfig {
                data_dir: dir.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );
        let profile = state.profiles.active();
        let kit_html = "<!doctype html><html><body><h1>Photosynthesis Kit</h1></body></html>";
        let kit = state
            .persist_new_lesson(
                &profile.db,
                &profile.blobs,
                CreateExplainerInput {
                    title: "Photosynthesis Kit".to_string(),
                    slug: Some("photosynthesis-kit".to_string()),
                    kind: ExplainerKind::Lesson,
                    difficulty: protocol::Difficulty::Intermediate,
                    summary: "Kit summary".to_string(),
                    subject: None,
                    topic: None,
                    tags: vec!["kit".to_string()],
                    pinned: false,
                    html_body: kit_html.to_string(),
                    version_note: Some("Initial kit".to_string()),
                    state: None,
                    store: None,
                },
                "kit HTML",
            )
            .expect("create kit lesson");

        let host = AppTutorHost::for_profile(Arc::clone(&state), profile.clone());
        let mut s = stage::Session::new("stage-1");
        s.feed("put leaf \"Leaf\"\n");
        s.finish();
        let stage_html = stage::page::stage_html(&s, "Live Stage", "en", "ltr");

        let written = host
            .save_stage_session(SaveStageSessionRequest {
                edit_target: Some(kit.summary.id.clone()),
                stage_id: "stage-1".to_string(),
                title: "Live Stage".to_string(),
                html: stage_html,
                lang: "en".to_string(),
                summary: "Leaf".to_string(),
            })
            .await
            .expect("save_stage_session succeeds")
            .expect("explainer write result");

        assert_ne!(
            written.explainer_id, kit.summary.id,
            "editing a non-stage kit lesson must create a new lesson rather than overwriting it"
        );
        let saved_board = profile
            .db
            .get_explainer(&written.explainer_id)
            .expect("saved stage board exists");
        assert_eq!(saved_board.summary.kind, ExplainerKind::Board);
        let reloaded_kit = profile
            .db
            .get_explainer(&kit.summary.id)
            .expect("kit lesson still exists");
        assert_eq!(reloaded_kit.summary.title, "Photosynthesis Kit");
        assert_eq!(reloaded_kit.summary.current_version, 1);
        let stored_kit_html = String::from_utf8(
            profile
                .blobs
                .read_explainer_file(&kit.summary.id, 1, "index.html")
                .expect("read kit html")
                .bytes,
        )
        .unwrap();
        assert_eq!(stored_kit_html, kit_html);

        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn infer_stage_category_files_physics_and_math_boards_into_active_syllabus() {
        let syl = standard();
        let radio = infer_stage_category(
            "Band to car radio",
            "Musician · Chemical → Kinetic · Radio wave → Electrical · Car speaker",
            Some(&syl),
            &[],
        );
        assert_eq!(radio.subject.as_deref(), Some("Physics"));

        let eq = infer_stage_category(
            "Where two equations agree",
            "Solve linear equations where y = x + 1 meets y = 5 - x",
            Some(&syl),
            &[],
        );
        assert_eq!(eq.subject.as_deref(), Some("Mathematics"));

        let bday = infer_stage_category(
            "Birthday Paradox: 23 people",
            "23 people, 365 days · Slide to guess the odds two share a birthday · 253 pairs",
            Some(&syl),
            &[],
        );
        assert_eq!(bday.subject.as_deref(), Some("Mathematics"));
    }

    #[test]
    fn infer_stage_category_refuses_thin_evidence_ties_and_substring_false_positives() {
        let syl = standard();
        // Single common keyword hit ("wave" -> 1 hit < 2) with no syllabus stays Unfiled rather than misfiling.
        let thin = infer_stage_category("Wave goodbye", "A short personal reminder", None, &[]);
        assert_eq!(thin.subject, None);

        // Exact 2-vs-2 tie between two domains stays Unfiled instead of picking by table order.
        let tie = infer_stage_category("Energy and atom", "Kinetic molecule", None, &[]);
        assert_eq!(tie.subject, None);
        // Exact tie inside active syllabus also stays Unfiled.
        let syl_tie = infer_stage_category("Photon and enzyme", "Velocity mitosis", Some(&syl), &[]);
        assert_eq!(syl_tie.subject, None);

        // Library matching uses whole-word boundaries: "Art" must not match "start", "Ions" must not match "equations".
        let lib = vec![
            Subject {
                id: "s-art".into(),
                slug: "art".into(),
                name: "Art".into(),
                color: String::new(),
                icon: String::new(),
                sort_order: 0,
                explainer_count: 0,
                topics: vec![Topic {
                    id: "t-ions".into(),
                    subject_id: "s-art".into(),
                    slug: "ions".into(),
                    name: "Ions".into(),
                    sort_order: 0,
                    explainer_count: 0,
                    mastery_pct: 0.0,
                }],
            },
        ];
        let false_sub = infer_stage_category("How to start", "Quick notes on transitions", None, &lib);
        assert_eq!(false_sub.subject, None);
    }

    async fn init_trail_test_state(prefix: &str) -> (std::path::PathBuf, Arc<AppState>) {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        let state = Arc::new(
            AppState::init(crate::state::AppStateConfig {
                data_dir: dir.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );
        (dir, state)
    }

    #[tokio::test]
    async fn bringing_back_an_earlier_page_adds_it_on_top_and_keeps_every_page() {
        use crate::state::LessonVersionMeta;
        use serde_json::json;

        let (dir, state) = init_trail_test_state("didactum-bring-back").await;
        let profile = state.profiles.active();
        let v1_html = "<!doctype html><html><head><title>Waves &amp; Superposition</title></head><body><h1>v1</h1></body></html>";
        let v1 = state
            .persist_new_lesson(
                &profile.db,
                &profile.blobs,
                CreateExplainerInput {
                    title: "Waves & Superposition".into(),
                    slug: Some("waves-bring-back".into()),
                    kind: ExplainerKind::Lesson,
                    html_body: v1_html.into(),
                    version_note: Some("v1".into()),
                    state: Some(json!({ "step": 2 })),
                    store: Some(json!({ "quiz-1": [[0]] })),
                    ..Default::default()
                },
                "v1 HTML",
            )
            .expect("create v1");
        let v1_bytes = profile.blobs.read_explainer_file(&v1.summary.id, 1, "index.html").expect("v1").bytes;
        let (orig_rev, orig_store) = (v1.state_revision, v1.store.clone());

        let v2_html = "<!doctype html><html><head><title>Waves Revised</title></head><body><h1>v2</h1></body></html>";
        let v2 = state
            .persist_lesson_version(
                &profile.db,
                &profile.blobs,
                &v1.summary.id,
                v2_html,
                LessonVersionMeta { note: "v2", title: Some("Waves Revised"), summary: None, what: "v2 HTML" },
            )
            .expect("create v2");
        assert_eq!((v2.summary.current_version, v2.summary.title.as_str()), (2, "Waves Revised"));

        let v3 = state
            .bring_back_version(&profile.db, &profile.blobs, &v1.summary.id, 1, "back")
            .expect("bring back v1");
        assert_eq!(v3.summary.current_version, 3);
        assert_eq!(v3.summary.title, "Waves & Superposition");
        assert_eq!(v3.state_revision, orig_rev);
        assert_eq!(v3.store, orig_store);
        let v3_bytes = profile.blobs.read_explainer_file(&v1.summary.id, 3, "index.html").expect("v3").bytes;
        let v2_bytes = profile.blobs.read_explainer_file(&v1.summary.id, 2, "index.html").expect("v2").bytes;
        assert_eq!(v3_bytes, v1_bytes, "v3 must equal v1 byte for byte");
        assert_eq!(v2_bytes, v2_html.as_bytes(), "v2 must stay unchanged");

        let noop = crate::commands::dispatch_command(
            &state,
            "bring_back_explainer_version",
            json!({ "explainerId": v1.summary.id, "version": 3, "note": "already current" }),
        )
        .await
        .expect("bring_back current");
        assert_eq!(noop["version"], json!(3));

        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bring_back_restores_state_title_and_keeps_renamed_states_title() {
        use crate::state::LessonVersionMeta;

        let (dir, state) = init_trail_test_state("didactum-bring-back-titles").await;
        let profile = state.profiles.active();
        // HTML <title> differs from the lesson title on purpose: bring-back must use the stored
        // version title column, never the page's <title> tag.
        let v1_html = "<!doctype html><html><head><title>Boilerplate HTML Tag</title></head><body><h1>v1</h1></body></html>";
        let v1 = state
            .persist_new_lesson(
                &profile.db,
                &profile.blobs,
                CreateExplainerInput {
                    title: "Original Waves Lesson".into(),
                    slug: Some("waves-title-history".into()),
                    kind: ExplainerKind::Lesson,
                    html_body: v1_html.into(),
                    version_note: Some("v1".into()),
                    ..Default::default()
                },
                "v1 HTML",
            )
            .expect("create v1");
        assert_eq!(v1.versions[0].title.as_deref(), Some("Original Waves Lesson"));

        let v2_html = "<!doctype html><html><head><title>Other HTML Tag</title></head><body><h1>v2</h1></body></html>";
        let v2 = state
            .persist_lesson_version(
                &profile.db,
                &profile.blobs,
                &v1.summary.id,
                v2_html,
                LessonVersionMeta {
                    note: "renamed",
                    title: Some("Renamed Standing Waves"),
                    summary: None,
                    what: "v2 HTML",
                },
            )
            .expect("create v2");
        assert_eq!(v2.summary.title, "Renamed Standing Waves");

        // Bring back v1: lesson title returns to v1's title, while v2 keeps its own renamed title.
        let v3 = state
            .bring_back_version(&profile.db, &profile.blobs, &v1.summary.id, 1, "back to v1")
            .expect("bring back v1");
        assert_eq!(v3.summary.current_version, 3);
        assert_eq!(v3.summary.title, "Original Waves Lesson");
        let title_of = |d: &protocol::ExplainerDetail, ver: i64| {
            d.versions
                .iter()
                .find(|v| v.version == ver)
                .and_then(|v| v.title.clone())
        };
        assert_eq!(title_of(&v3, 1).as_deref(), Some("Original Waves Lesson"));
        assert_eq!(title_of(&v3, 2).as_deref(), Some("Renamed Standing Waves"));
        assert_eq!(title_of(&v3, 3).as_deref(), Some("Original Waves Lesson"));

        // Bringing back v2 restores v2's renamed title.
        let v4 = state
            .bring_back_version(&profile.db, &profile.blobs, &v1.summary.id, 2, "back to v2")
            .expect("bring back v2");
        assert_eq!(v4.summary.current_version, 4);
        assert_eq!(v4.summary.title, "Renamed Standing Waves");

        // A state without a stored title (pre-upgrade older row, e.g. from an older archive)
        // keeps the lesson's current title when brought back.
        let mut arc = profile
            .db
            .export_archive("Learner", Some(profile.blobs.root()))
            .expect("export archive");
        let v1_row = arc
            .explainer_versions
            .iter_mut()
            .find(|v| v["explainer_id"] == v1.summary.id && v["version"] == 1)
            .expect("v1 in archive");
        assert_eq!(v1_row["title"], serde_json::json!("Original Waves Lesson"));
        v1_row.remove("title");

        let (dir2, state2) = init_trail_test_state("didactum-bring-back-legacy").await;
        let profile2 = state2.profiles.active();
        profile2
            .db
            .merge_archive(&arc, Some(profile2.blobs.root()), None)
            .expect("merge archive");
        let v5 = state2
            .bring_back_version(&profile2.db, &profile2.blobs, &v1.summary.id, 1, "back to untitled")
            .expect("bring back untitled v1");
        assert_eq!(v5.summary.current_version, 5);
        assert_eq!(
            v5.summary.title, "Renamed Standing Waves",
            "bringing back a state with no stored title must keep the lesson's current title"
        );

        state2.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir2);
        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_turn_leaves_its_artifacts_in_the_conversation() {
        use crate::state::LessonVersionMeta;
        use serde_json::json;

        let (dir, state) = init_trail_test_state("didactum-trail-turn").await;
        let profile = state.profiles.active();
        let conv = profile.db.create_conversation("Waves Chat", None, None).expect("conv");
        let lesson = state
            .persist_new_lesson(
                &profile.db,
                &profile.blobs,
                CreateExplainerInput {
                    title: "Waves".into(),
                    slug: Some("waves-trail-turn".into()),
                    kind: ExplainerKind::Lesson,
                    html_body: "<!doctype html><html><head><title>Waves</title></head><body>v1</body></html>".into(),
                    version_note: Some("v1".into()),
                    ..Default::default()
                },
                "v1 HTML",
            )
            .expect("lesson");

        // Opened at turn start (B1a), then Made on v2 during the turn (B1b), then attached to the saved reply (B1c).
        assert!(profile.db.record_trail(&conv.id, &lesson.summary.id, None, protocol::TrailOrigin::Opened).expect("opened").is_some());
        let v2 = state
            .persist_lesson_version(
                &profile.db,
                &profile.blobs,
                &lesson.summary.id,
                "<!doctype html><html><head><title>Waves v2</title></head><body>v2</body></html>",
                LessonVersionMeta { note: "v2", title: Some("Waves v2"), summary: None, what: "v2 HTML" },
            )
            .expect("v2");
        assert!(profile.db.record_trail(&conv.id, &lesson.summary.id, Some(v2.summary.current_version), protocol::TrailOrigin::Made).expect("made").is_some());
        let saved_msg = profile
            .db
            .append_message(db::AppendMessageInput {
                conversation_id: conv.id.clone(),
                role: "assistant".into(),
                content: "Updated.".into(),
                reasoning: None,
                tool_calls: Vec::new(),
                attachment_ids: Vec::new(),
            })
            .expect("msg");
        assert_eq!(profile.db.attach_trail_to_message(&conv.id, &saved_msg.id).expect("attach"), 1);

        let list = crate::commands::dispatch_command(&state, "list_conversation_trail", json!({ "conversationId": conv.id }))
            .await
            .expect("list_conversation_trail");
        let entries = list.as_array().expect("trail array");
        assert_eq!(entries.len(), 2);
        assert_eq!((&entries[0]["origin"], &entries[0]["version"], entries[0]["messageId"].is_null()), (&json!("opened"), &json!(1), true));
        assert_eq!((&entries[1]["origin"], &entries[1]["version"], &entries[1]["messageId"]), (&json!("made"), &json!(2), &json!(saved_msg.id)));

        let ok = crate::commands::dispatch_command(&state, "trail_visit", json!({ "conversationId": conv.id, "explainerId": lesson.summary.id })).await.expect("visit");
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(profile.db.get_conversation(&conv.id).expect("conv").active_explainer_id.as_deref(), Some(lesson.summary.id.as_str()));
        let miss = crate::commands::dispatch_command(&state, "trail_visit", json!({ "conversationId": conv.id, "explainerId": "not-on-trail" })).await.expect("miss");
        assert_eq!(miss["ok"], json!(false));

        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_patch_about_something_else_leaves_the_lesson_alone() {
        use protocol::locale::DEFAULT_LOCALE;
        use serde_json::json;

        let (dir, state) = init_trail_test_state("didactum-judge-write-host").await;
        let profile = state.profiles.active();
        let conv = profile.db.create_conversation("Science", None, None).expect("conv");
        let photo_html = "<!doctype html><html><head><title>Photosynthesis in Plants</title></head><body><article><h1>Photosynthesis in Plants</h1><p>Green plants absorb sunlight using chlorophyll molecules inside chloroplasts, converting carbon dioxide and water into glucose sugar and releasing oxygen gas into Earth's atmosphere during every bright daytime growth cycle.</p><svg viewBox='0 0 9 9'></svg></article></body></html>";
        let lesson = state
            .persist_new_lesson(
                &profile.db,
                &profile.blobs,
                CreateExplainerInput {
                    title: "Photosynthesis in Plants".into(),
                    slug: Some("photosynthesis-in-plants".into()),
                    kind: ExplainerKind::Lesson,
                    html_body: photo_html.into(),
                    version_note: Some("v1".into()),
                    ..Default::default()
                },
                "photo HTML",
            )
            .expect("create photo lesson");
        let orig_bytes = profile
            .blobs
            .read_explainer_file(&lesson.summary.id, 1, "index.html")
            .expect("photo v1 bytes")
            .bytes;
        profile
            .db
            .record_trail(&conv.id, &lesson.summary.id, Some(1), protocol::TrailOrigin::Made)
            .expect("trail");

        let host = AppTutorHost::for_profile(Arc::clone(&state), profile.clone())
            .for_conversation(conv.id.clone());

        // 1. Updating the photosynthesis lesson with an unrelated 30-word Roman aqueducts page
        //    leaves the photosynthesis lesson untouched at v1 and creates a second artifact.
        let rome_html = "<!doctype html><html><head><title>Roman Aqueduct Engineering</title></head><body><article><h1>Roman Aqueduct Engineering</h1><p>Ancient Roman engineers built arched masonry bridges and gentle gravity channels across deep mountain valleys to deliver clean spring water into bustling urban bathhouses, fountains, and public cisterns across imperial provinces.</p><svg viewBox='0 0 9 9'></svg></article></body></html>";
        let mut turn = tutor::TurnMade::new();
        let rerouted_new = tutor::execute_make(
            &host,
            &json!({
                "kind": "lesson",
                "update": lesson.summary.id,
                "title": "Roman Aqueduct Engineering",
                "html": rome_html,
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(rerouted_new.record.ok, "{}", rerouted_new.compact_json);
        let new_id = rerouted_new.record.explainer_id.clone().expect("new id");
        assert_ne!(new_id, lesson.summary.id, "must save as a separate artifact");
        let new_json: serde_json::Value = serde_json::from_str(&rerouted_new.compact_json).unwrap();
        assert!(
            new_json["rerouted"]
                .as_str()
                .is_some_and(|s| s.contains("Photosynthesis in Plants")),
            "expected rerouted note, got: {new_json}"
        );
        assert!(rerouted_new.record.summary.starts_with("Created"));

        let photo_after = profile.db.get_explainer(&lesson.summary.id).expect("photo still exists");
        assert_eq!(photo_after.summary.current_version, 1);
        assert_eq!(photo_after.summary.title, "Photosynthesis in Plants");
        let photo_bytes_after = profile
            .blobs
            .read_explainer_file(&lesson.summary.id, 1, "index.html")
            .expect("photo v1 bytes after")
            .bytes;
        assert_eq!(photo_bytes_after, orig_bytes, "original lesson bytes must stay intact");

        let rome_saved = profile.db.get_explainer(&new_id).expect("new rome lesson");
        assert_eq!(rome_saved.summary.title, "Roman Aqueduct Engineering");
        assert_eq!(rome_saved.summary.current_version, 1);

        // 2. Creating a twin of the photosynthesis lesson in the same conversation (without `update`)
        //    reroutes to updating the existing lesson to version 2.
        let mut turn2 = tutor::TurnMade::new();
        let rerouted_upd = tutor::execute_make(
            &host,
            &json!({
                "kind": "lesson",
                "title": "How Plants Make Glucose",
                "html": photo_html,
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn2,
        )
        .await;
        assert!(rerouted_upd.record.ok, "{}", rerouted_upd.compact_json);
        assert_eq!(rerouted_upd.record.explainer_id.as_deref(), Some(lesson.summary.id.as_str()));
        let upd_json: serde_json::Value = serde_json::from_str(&rerouted_upd.compact_json).unwrap();
        assert!(
            upd_json["rerouted"]
                .as_str()
                .is_some_and(|s| s.contains("Photosynthesis in Plants")),
            "expected rerouted note on twin update, got: {upd_json}"
        );
        assert_eq!(upd_json["version"], json!(2));
        assert!(rerouted_upd.record.summary.starts_with("Updated"));

        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn app_tutor_host_show_forwards_to_control_hub_at_tutor_reach() {
        let (dir, state) = init_trail_test_state("didactum-tutor-show").await;
        let mut rx = state.control.subscribe_events();
        let reply_state = Arc::clone(&state);
        let responder = tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if let AppEvent::Control(crate::control::ControlEvent::Show { id, level, op }) = ev
                {
                    assert_eq!(level, "tutor");
                    assert_eq!(op["view"], serde_json::json!("review"));
                    assert!(reply_state
                        .control
                        .reply_show(&id, true, Some("opened".to_string()), None));
                    break;
                }
            }
        });

        let host = AppTutorHost::new(Arc::clone(&state));
        let res = host
            .show(tutor::ShowRequest {
                view: Some("review".to_string()),
                ..Default::default()
            })
            .await
            .expect("show succeeds");
        responder.await.expect("responder joined");
        assert_eq!(res.outcome, "opened");
        assert!(res.state.contains("you: tutor reach"), "state={}", res.state);

        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
