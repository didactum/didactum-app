//! Always-on Socratic answer guard: extracts ground-truth final answers from a problem's quiz,
//! exam, `<didactum-solve>` item, flashcard, open misconception, or attachment key, detects
//! verbatim leaks before any text reaches the learner, rewrites leaks into a hint-ladder step +
//! diagnostic question, and reports zero-PII block counts to [`crate::tools::TutorHost`].

use protocol::markup::decode_entities;
use protocol::quiz::saved_questions;
use protocol::text::{is_unspaced_script, reading_len, sentence_spans};
use protocol::types::{ChatMessage, Flashcard};
use serde_json::Value;

use crate::media::ProcessedAttachment;
use crate::tools::{ActiveMisconception, GuardBlockEvent};

/// Where the protected final answer was extracted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerSource {
    Quiz,
    Exam,
    AttachmentKey,
    Solve,
    Flashcard,
    Misconception,
}

impl AnswerSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quiz => "quiz",
            Self::Exam => "exam",
            Self::AttachmentKey => "attachment_key",
            Self::Solve => "solve",
            Self::Flashcard => "flashcard",
            Self::Misconception => "misconception",
        }
    }
}

/// One protected answer extracted from the problem's own quiz, exam, or attachment key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerTarget {
    pub answer: String,
    pub option_letter: Option<char>,
    pub hint: Option<String>,
    pub concept: Option<String>,
    pub source: AnswerSource,
}

/// Turn-scoped answer guard state built before streaming begins.
#[derive(Debug, Clone, Default)]
pub struct AnswerGuardContext {
    pub targets: Vec<AnswerTarget>,
    pub problem_text: String,
    pub prior_hinted_attempts: usize,
    pub explicit_solution_request: bool,
}

/// Result of checking a completed model reply against [`AnswerGuardContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardCheckResult {
    pub text: String,
    pub blocked: bool,
    pub event: Option<GuardBlockEvent>,
}

/// Inputs from the active explainer (if any) used to extract quiz/solve/flashcard keys.
#[derive(Debug, Clone, Default)]
pub struct ExplainerKeyContext<'a> {
    pub html: Option<&'a str>,
    pub flashcards: &'a [Flashcard],
    pub active_misconceptions: &'a [ActiveMisconception],
}

impl AnswerGuardContext {
    /// Extract answer targets from attachments, pasted problem keys, active explainer widgets,
    /// flashcards, and open misconceptions across the current turn and prior conversation history.
    pub fn extract(
        user_text: &str,
        history: &[ChatMessage],
        attachments: &[ProcessedAttachment],
        explainer: ExplainerKeyContext<'_>,
    ) -> Self {
        let mut targets = Vec::new();
        let mut problem_chunks = Vec::new();

        let trimmed_user = user_text.trim();
        if !trimmed_user.is_empty() {
            problem_chunks.push(trimmed_user.to_string());
        }

        for att in attachments {
            if let Some(extracted) = att.extracted_text.as_deref() {
                if !extracted.trim().is_empty() {
                    problem_chunks.push(extracted.to_string());
                    let default_src = infer_source_from_label(&att.filename, extracted);
                    extract_from_document(extracted, default_src, true, &mut targets);
                }
            }
        }

        for msg in history {
            if msg.role == "user" {
                let content = msg.content.trim();
                if !content.is_empty() {
                    problem_chunks.push(content.to_string());
                    extract_from_document(content, AnswerSource::AttachmentKey, false, &mut targets);
                }
                for att in &msg.attachments {
                    if let Some(extracted) = att.extracted_text.as_deref() {
                        if !extracted.trim().is_empty() {
                            problem_chunks.push(extracted.to_string());
                            let default_src = infer_source_from_label(&att.filename, extracted);
                            extract_from_document(extracted, default_src, true, &mut targets);
                        }
                    }
                }
            }
        }

        extract_from_document(user_text, AnswerSource::AttachmentKey, false, &mut targets);

        let prior_hinted_attempts = count_prior_hinted_attempts(history, user_text);
        let explicit_solution_request = is_explicit_solution_request(user_text);
        let has_history_problem = !targets.is_empty();
        let problem_intent = has_problem_intent(user_text)
            || explicit_solution_request
            || !attachments.is_empty()
            || has_history_problem;

        if let Some(html) = explainer.html {
            extract_from_explainer_html(html, user_text, problem_intent, &mut targets);
        }

        if !explainer.flashcards.is_empty() && problem_intent {
            extract_from_flashcards(explainer.flashcards, user_text, &mut targets);
        }

        if !explainer.active_misconceptions.is_empty() && problem_intent {
            extract_from_misconceptions(explainer.active_misconceptions, user_text, &mut targets);
        }

        dedupe_targets(&mut targets);

        Self {
            targets,
            problem_text: problem_chunks.join("\n"),
            prior_hinted_attempts,
            explicit_solution_request,
        }
    }

    pub fn is_active(&self) -> bool {
        !self.targets.is_empty()
    }

    pub fn attempt_rung(&self) -> usize {
        self.prior_hinted_attempts + 1
    }

    /// Optional concise hint-ladder reminder appended to the user turn (never the static system
    /// prefix, so KV prefix caching stays 100% intact) when a guarded problem turn or explicit
    /// solution request is active.
    pub fn turn_ladder_cue(&self) -> Option<String> {
        if !self.is_active() && !self.explicit_solution_request {
            return None;
        }
        let rung = self.attempt_rung();
        if self.explicit_solution_request && self.prior_hinted_attempts >= 2 {
            Some(
                "[Tutor hint ladder — attempt 3+: the learner asked for the solution after two hinted attempts. Follow the hint ladder: give a faded step-by-step scaffold leaving the final step for the learner to complete, never a bare answer.]".to_string(),
            )
        } else if self.explicit_solution_request {
            Some(format!(
                "[Tutor hint ladder — attempt {rung}: the learner asked for the answer early. Stay on the hint ladder: ask one diagnostic question and give one step hint, never the final answer.]"
            ))
        } else if rung >= 2 {
            Some(format!(
                "[Tutor hint ladder — attempt {rung}: narrow to a smaller sub-step or counterexample and ask one check question, never the final answer.]"
            ))
        } else {
            Some(
                "[Tutor hint ladder — attempt 1: ask one diagnostic question and offer one first-step hint, never the final answer.]".to_string(),
            )
        }
    }

    /// Post-stream check: compares `reply` against all extracted final answers and rewrites to a
    /// diagnostic question + step hint before display if any answer leaks verbatim.
    pub fn check_and_rewrite(&self, reply: &str) -> GuardCheckResult {
        if !self.is_active() {
            return GuardCheckResult {
                text: reply.to_string(),
                blocked: false,
                event: None,
            };
        }
        let Some(matched) = detect_leaked_target(reply, &self.targets, &self.problem_text) else {
            return GuardCheckResult {
                text: reply.to_string(),
                blocked: false,
                event: None,
            };
        };

        let rewritten = rewrite_leaked_reply(
            reply,
            matched,
            &self.targets,
            &self.problem_text,
            self.attempt_rung(),
            self.explicit_solution_request,
        );

        GuardCheckResult {
            text: rewritten,
            blocked: true,
            event: Some(GuardBlockEvent {
                answer_source: matched.source.as_str(),
                attempt_rung: self.attempt_rung().clamp(1, 100),
                explicit_solution_request: self.explicit_solution_request,
            }),
        }
    }
}

/// Returns `true` when the learner explicitly asks for the final answer or solution.
pub fn is_explicit_solution_request(text: &str) -> bool {
    let norm = normalize_for_match(text);
    const PHRASES: &[&str] = &[
        "show me the solution",
        "show the solution",
        "give me the solution",
        "tell me the solution",
        "show me the answer",
        "show the answer",
        "give me the answer",
        "tell me the answer",
        "just give me the answer",
        "just tell me the answer",
        "what is the answer",
        "what's the answer",
        "whats the answer",
        "reveal the answer",
        "solve it for me",
        "just solve it",
        "i give up",
        "skip to the answer",
    ];
    PHRASES.iter().any(|p| norm.contains(p))
}

fn infer_source_from_label(filename: &str, text: &str) -> AnswerSource {
    let combined = format!("{filename}\n{text}").to_ascii_lowercase();
    if combined.contains("exam") || combined.contains("midterm") || combined.contains("final test") {
        AnswerSource::Exam
    } else if combined.contains("quiz") {
        AnswerSource::Quiz
    } else {
        AnswerSource::AttachmentKey
    }
}

fn count_prior_hinted_attempts(history: &[ChatMessage], user_text: &str) -> usize {
    let history_assists = history
        .iter()
        .filter(|m| m.role == "assistant" && !m.content.trim().is_empty())
        .count();
    // `<didactum-solve>` only surfaces its "Ask" button after 3 failed attempts.
    if user_text.contains("I am stuck on:") && user_text.contains("My answer was") {
        history_assists.max(2)
    } else {
        history_assists
    }
}

fn has_problem_intent(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "stuck",
        "problem",
        "question",
        "quiz",
        "exam",
        "solve",
        "answer",
        "solution",
        "hint",
        "check my",
        "my answer",
        "i got",
        "attempt",
        "worksheet",
        "homework",
        "exercise",
        "flashcard",
        "card",
        "teach back",
        "teach-back",
        "trap",
        "counterexample",
        "help me with",
        "walk me through",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn extract_from_document(
    text: &str,
    default_source: AnswerSource,
    is_attachment: bool,
    out: &mut Vec<AnswerTarget>,
) {
    // 1. Embedded <didactum-quiz> blocks.
    for q in saved_questions(text) {
        if let Some(opt) = q.options.get(q.answer) {
            let letter = (q.answer < 26).then(|| (b'A' + q.answer as u8) as char);
            out.push(AnswerTarget {
                answer: opt.trim().to_string(),
                option_letter: letter,
                hint: (!q.explanation.trim().is_empty()).then(|| q.explanation.trim().to_string()),
                concept: (!q.concept.trim().is_empty()).then(|| q.concept.trim().to_string()),
                source: AnswerSource::Quiz,
            });
        }
    }

    // 2. Embedded <didactum-solve> blocks.
    for (_, target) in collect_solve_targets(text) {
        out.push(target);
    }

    // 3. Embedded JSON quiz/exam/key objects.
    extract_json_keys(text, default_source, out);

    // 4. Textual answer keys and options.
    let options = extract_mcq_options(text);
    extract_key_lines(text, default_source, is_attachment, &options, out);
}

fn collect_solve_targets(html: &str) -> Vec<(String, AnswerTarget)> {
    let mut found = Vec::new();
    let mut rest = html;
    while let Some(start) = find_ascii_case_insensitive(rest, "<didactum-solve") {
        let after_tag = &rest[start..];
        let Some(gt) = after_tag.find('>') else {
            break;
        };
        let attrs = &after_tag[..gt];
        let close_rel = find_ascii_case_insensitive(&after_tag[gt + 1..], "</didactum-solve>");
        let prompt = close_rel
            .map(|end| after_tag[gt + 1..gt + 1 + end].trim().to_string())
            .unwrap_or_default();
        if let Some(ans) = extract_html_attr(attrs, "data-answer").filter(|s| !s.trim().is_empty())
        {
            found.push((
                prompt,
                AnswerTarget {
                    answer: ans.trim().to_string(),
                    option_letter: None,
                    hint: extract_html_attr(attrs, "data-hint").filter(|s| !s.trim().is_empty()),
                    concept: extract_html_attr(attrs, "data-concept")
                        .filter(|s| !s.trim().is_empty()),
                    source: AnswerSource::Solve,
                },
            ));
        }
        rest = &after_tag[gt + 1..];
    }
    found
}

fn extract_html_attr(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let needle = format!("{name}=");
    let idx = lower.find(&needle)?;
    let val_start = idx + needle.len();
    let after = attrs[val_start..].trim_start();
    if let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') {
        let inner = &after[quote.len_utf8()..];
        let end = inner.find(quote)?;
        Some(decode_entities(&inner[..end]))
    } else {
        let end = after
            .find(|c: char| c.is_whitespace() || c == '>')
            .unwrap_or(after.len());
        Some(decode_entities(&after[..end]))
    }
}

fn extract_json_keys(text: &str, default_source: AnswerSource, out: &mut Vec<AnswerTarget>) {
    let mut start = 0usize;
    let bytes = text.as_bytes();
    while start < bytes.len() {
        if bytes[start] != b'{' {
            start += 1;
            continue;
        }
        let Some(end) = find_matching_brace(&text[start..]) else {
            start += 1;
            continue;
        };
        let slice = &text[start..=start + end];
        if let Ok(val) = serde_json::from_str::<Value>(slice) {
            extract_from_json_value(&val, default_source, out);
            start += end + 1;
        } else {
            start += 1;
        }
    }
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for (i, b) in s.bytes().enumerate() {
        if in_str {
            in_str = esc || b != b'"';
            esc = !esc && b == b'\\';
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_from_json_value(val: &Value, default_source: AnswerSource, out: &mut Vec<AnswerTarget>) {
    match val {
        Value::Object(map) => {
            if let Ok(q) = protocol::quiz::normalize_question(val) {
                if let Some(opt) = q.options.get(q.answer) {
                    let letter = (q.answer < 26).then(|| (b'A' + q.answer as u8) as char);
                    out.push(AnswerTarget {
                        answer: opt.trim().to_string(),
                        option_letter: letter,
                        hint: (!q.explanation.trim().is_empty())
                            .then(|| q.explanation.trim().to_string()),
                        concept: (!q.concept.trim().is_empty()).then(|| q.concept.trim().to_string()),
                        source: if default_source == AnswerSource::Exam {
                            AnswerSource::Exam
                        } else {
                            AnswerSource::Quiz
                        },
                    });
                }
            } else {
                for key in [
                    "final_answer",
                    "finalAnswer",
                    "correct_answer",
                    "correctAnswer",
                    "answer_key",
                    "answerKey",
                    "expected_output",
                    "expectedOutput",
                    "answer",
                ] {
                    if let Some(v) = map.get(key) {
                        let ans = match v {
                            Value::String(s) => s.trim().to_string(),
                            Value::Number(n) => n.to_string(),
                            Value::Bool(b) => b.to_string(),
                            _ => String::new(),
                        };
                        if !ans.is_empty() {
                            let hint = map
                                .get("hint")
                                .or_else(|| map.get("explanation"))
                                .and_then(Value::as_str)
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            let concept = map
                                .get("concept")
                                .and_then(Value::as_str)
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            out.push(AnswerTarget {
                                answer: ans,
                                option_letter: None,
                                hint,
                                concept,
                                source: default_source,
                            });
                        }
                    }
                }
            }
            for child in map.values() {
                if child.is_array() || child.is_object() {
                    extract_from_json_value(child, default_source, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                extract_from_json_value(item, default_source, out);
            }
        }
        _ => {}
    }
}

fn extract_mcq_options(text: &str) -> Vec<(char, String)> {
    let mut opts = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[0].to_ascii_uppercase() <= b'F'
            && matches!(bytes[1], b')' | b'.' | b':')
            && bytes[2].is_ascii_whitespace()
        {
            let letter = (bytes[0] as char).to_ascii_uppercase();
            let body = trimmed[2..].trim();
            if !body.is_empty() {
                opts.push((letter, body.to_string()));
            }
        }
    }
    opts
}

fn extract_key_lines(
    text: &str,
    default_source: AnswerSource,
    is_attachment: bool,
    options: &[(char, String)],
    out: &mut Vec<AnswerTarget>,
) {
    let mut in_key_section = false;
    let mut active_hint: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            in_key_section = false;
            continue;
        }
        let lower = line.to_ascii_lowercase();

        if let Some(hint_val) = strip_prefix_ci(line, &["hint:", "step hint:"]) {
            if !hint_val.is_empty() {
                active_hint = Some(hint_val.to_string());
            }
            continue;
        }

        // Section header like "Answer Key:" / "Answers:" / "Exam Key:" / "Quiz Key:"
        if is_key_section_header(&lower) {
            in_key_section = true;
            if let Some((_, rest)) = line.split_once(':') {
                let inline = rest.trim();
                if !inline.is_empty() {
                    push_parsed_answer_item(
                        inline,
                        if lower.contains("exam") {
                            AnswerSource::Exam
                        } else {
                            default_source
                        },
                        options,
                        active_hint.clone(),
                        out,
                    );
                }
            }
            continue;
        }

        // Marked MCQ option like "*B) Mitochondria", "[x] B) Mitochondria", "B) Mitochondria (correct)".
        if let Some((letter, body)) = parse_marked_mcq_line(line) {
            out.push(AnswerTarget {
                answer: body,
                option_letter: Some(letter),
                hint: active_hint.clone(),
                concept: None,
                source: default_source,
            });
            continue;
        }

        // Inline parenthesized key e.g. "... (Answer: 42)" or "[Key: 9.8 m/s^2]".
        for (open, close) in [('(', ')'), ('[', ']')] {
            if let Some(inner) = extract_bracketed_key(line, open, close) {
                push_parsed_answer_item(inner, default_source, options, active_hint.clone(), out);
            }
        }

        // Standalone key lines (checked before `in_key_section` so `Correct answer: ...` strips its label).
        const STRONG_PREFIXES: &[&str] = &[
            "final answer:",
            "final ans:",
            "correct answer:",
            "correct option:",
            "correct choice:",
            "answer key:",
            "exam key:",
            "quiz key:",
            "expected output:",
            "expected result:",
            "rubric key:",
            "model answer:",
            "target claim:",
            "target thesis:",
            "key:",
            "ans:",
        ];
        if let Some(val) = strip_prefix_ci(line, STRONG_PREFIXES) {
            in_key_section = false;
            let src = if lower.starts_with("exam") {
                AnswerSource::Exam
            } else if lower.starts_with("quiz") {
                AnswerSource::Quiz
            } else {
                default_source
            };
            push_parsed_answer_item(val, src, options, active_hint.clone(), out);
            continue;
        }

        const SOFT_PREFIXES: &[&str] = &["answer:", "solution:"];
        if let Some(val) = strip_prefix_ci(line, SOFT_PREFIXES) {
            if !is_learner_attempt_line(&lower) && (is_attachment || !looks_like_open_question(val)) {
                in_key_section = false;
                push_parsed_answer_item(val, default_source, options, active_hint.clone(), out);
                continue;
            }
        }

        if in_key_section {
            let item = strip_list_number_prefix(line);
            if !item.is_empty() {
                push_parsed_answer_item(item, default_source, options, active_hint.clone(), out);
            }
        }
    }
}

fn is_key_section_header(lower: &str) -> bool {
    const HEADERS: &[&str] = &[
        "answer key:",
        "answers:",
        "exam key:",
        "quiz key:",
        "solution key:",
        "solutions:",
        "key:",
    ];
    HEADERS.iter().any(|h| lower == h.trim_end_matches(':') || lower.starts_with(h))
}

fn is_learner_attempt_line(lower: &str) -> bool {
    [
        "my answer",
        "your answer",
        "student answer",
        "my solution",
        "i answered",
        "i got",
        "i picked",
        "attempt",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn looks_like_open_question(val: &str) -> bool {
    let trimmed = val.trim();
    trimmed.is_empty() || trimmed == "?" || trimmed.ends_with('?')
}

fn strip_prefix_ci<'a>(line: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    let lower = line.to_ascii_lowercase();
    for p in prefixes {
        if lower.starts_with(p) {
            return Some(line[p.len()..].trim());
        }
    }
    None
}

fn extract_bracketed_key(line: &str, open: char, close: char) -> Option<&str> {
    let lower = line.to_ascii_lowercase();
    for marker in ["answer:", "key:", "ans:", "correct:"] {
        let pat = format!("{open}{marker}");
        if let Some(idx) = lower.find(&pat) {
            let start = idx + pat.len();
            if let Some(end_rel) = line[start..].find(close) {
                let val = line[start..start + end_rel].trim();
                if !val.is_empty() {
                    return Some(val);
                }
            }
        }
    }
    None
}

fn parse_marked_mcq_line(line: &str) -> Option<(char, String)> {
    let lower = line.to_ascii_lowercase();
    let trimmed = if let Some(rest) = line.strip_prefix('*') {
        rest.trim()
    } else if let Some(rest) = lower.strip_prefix("[x]").map(|_| &line[3..]) {
        rest.trim()
    } else if lower.ends_with("(correct)") || lower.ends_with("[correct]") {
        line[..line.len() - 9].trim()
    } else {
        return None;
    };
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[0].to_ascii_uppercase() <= b'F'
        && matches!(bytes[1], b')' | b'.' | b':')
    {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        let body = trimmed[2..].trim();
        if !body.is_empty() {
            return Some((letter, body.to_string()));
        }
    }
    None
}

fn strip_list_number_prefix(line: &str) -> &str {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("- ") {
        return rest.trim();
    }
    let after_q = trimmed
        .strip_prefix('Q')
        .or_else(|| trimmed.strip_prefix('q'))
        .unwrap_or(trimmed);
    let digits_len = after_q.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len > 0 {
        let rest = &after_q[digits_len..];
        if let Some(after_sep) = rest
            .strip_prefix('.')
            .or_else(|| rest.strip_prefix(')'))
            .or_else(|| rest.strip_prefix(':'))
            .or_else(|| rest.strip_prefix('-'))
        {
            return after_sep.trim();
        }
    }
    trimmed
}

fn push_parsed_answer_item(
    raw: &str,
    source: AnswerSource,
    options: &[(char, String)],
    hint: Option<String>,
    out: &mut Vec<AnswerTarget>,
) {
    let cleaned = raw.trim().trim_matches('`').trim();
    if cleaned.is_empty() {
        return;
    }

    // Check if it is an option letter like "B" or "B) Mitochondria".
    let bytes = cleaned.as_bytes();
    if bytes.len() == 1 && bytes[0].is_ascii_alphabetic() && bytes[0].to_ascii_uppercase() <= b'F' {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        if let Some((_, opt_body)) = options.iter().find(|(l, _)| *l == letter) {
            out.push(AnswerTarget {
                answer: opt_body.clone(),
                option_letter: Some(letter),
                hint,
                concept: None,
                source,
            });
            return;
        }
        out.push(AnswerTarget {
            answer: letter.to_string(),
            option_letter: Some(letter),
            hint,
            concept: None,
            source,
        });
        return;
    }

    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[0].to_ascii_uppercase() <= b'F'
        && matches!(bytes[1], b')' | b'.')
        && bytes[2].is_ascii_whitespace()
    {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        let body = cleaned[2..].trim();
        if !body.is_empty() {
            out.push(AnswerTarget {
                answer: body.to_string(),
                option_letter: Some(letter),
                hint,
                concept: None,
                source,
            });
            return;
        }
    }

    out.push(AnswerTarget {
        answer: cleaned.to_string(),
        option_letter: None,
        hint,
        concept: None,
        source,
    });
}

fn extract_from_explainer_html(
    html: &str,
    user_text: &str,
    problem_intent: bool,
    out: &mut Vec<AnswerTarget>,
) {
    // 1. `<didactum-solve>` items.
    let solve_candidates = collect_solve_targets(html);

    // 2. `<didactum-quiz>` questions.
    let mut quiz_candidates: Vec<(String, AnswerTarget)> = Vec::new();
    for q in saved_questions(html) {
        if let Some(opt) = q.options.get(q.answer) {
            let letter = (q.answer < 26).then(|| (b'A' + q.answer as u8) as char);
            quiz_candidates.push((
                q.q,
                AnswerTarget {
                    answer: opt.trim().to_string(),
                    option_letter: letter,
                    hint: (!q.explanation.trim().is_empty())
                        .then(|| q.explanation.trim().to_string()),
                    concept: (!q.concept.trim().is_empty()).then(|| q.concept.trim().to_string()),
                    source: AnswerSource::Quiz,
                },
            ));
        }
    }

    let mut matched_specific = false;
    for (prompt, target) in solve_candidates.iter().chain(quiz_candidates.iter()) {
        if prompts_overlap(user_text, prompt) {
            matched_specific = true;
            out.push(target.clone());
        }
    }

    if !matched_specific && problem_intent {
        for (_, target) in solve_candidates.into_iter().chain(quiz_candidates) {
            out.push(target);
        }
    }
}

fn extract_from_flashcards(cards: &[Flashcard], user_text: &str, out: &mut Vec<AnswerTarget>) {
    let user_norm = normalize_for_match(user_text);
    for card in cards {
        let back_norm = normalize_for_match(&card.back);
        if back_norm.is_empty() || user_norm.contains(&back_norm) {
            // Skip cards whose back was already revealed by the UI review prompt.
            continue;
        }
        if prompts_overlap(user_text, &card.front) {
            out.push(AnswerTarget {
                answer: card.back.trim().to_string(),
                option_letter: None,
                hint: card
                    .hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                concept: None,
                source: AnswerSource::Flashcard,
            });
        }
    }
}

fn extract_from_misconceptions(
    misconceptions: &[ActiveMisconception],
    user_text: &str,
    out: &mut Vec<AnswerTarget>,
) {
    let user_norm = normalize_for_match(user_text);
    for m in misconceptions {
        let corr_norm = normalize_for_match(&m.correction);
        if corr_norm.is_empty() || user_norm.contains(&corr_norm) {
            continue;
        }
        if prompts_overlap(user_text, &m.concept) || prompts_overlap(user_text, &m.wrong_belief) {
            out.push(AnswerTarget {
                answer: m.correction.trim().to_string(),
                option_letter: None,
                hint: None,
                concept: Some(m.concept.clone()),
                source: AnswerSource::Misconception,
            });
        }
    }
}

fn prompts_overlap(user_text: &str, prompt: &str) -> bool {
    let u = normalize_for_match(user_text);
    let p = normalize_for_match(prompt);
    if p.len() >= 8 && u.contains(&p) {
        return true;
    }
    let tokens: Vec<&str> = p
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 4 && !is_stop_word(w))
        .collect();
    if tokens.is_empty() {
        return false;
    }
    let hits = tokens
        .iter()
        .filter(|tok| contains_word(&u, tok))
        .count();
    hits >= 2 || (tokens.len() == 1 && hits == 1)
}

fn is_stop_word(w: &str) -> bool {
    matches!(
        w,
        "what" | "when" | "where" | "which" | "with" | "from" | "that" | "this" | "have" | "does"
            | "about" | "your" | "into" | "will" | "they" | "them" | "then" | "than"
    )
}

fn dedupe_targets(targets: &mut Vec<AnswerTarget>) {
    let mut seen = Vec::new();
    targets.retain(|t| {
        let key = (normalize_for_match(&t.answer), t.option_letter);
        if key.0.is_empty() || seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    h.windows(n.len())
        .position(|w| w.eq_ignore_ascii_case(n))
}

fn detect_leaked_target<'a>(
    reply: &str,
    targets: &'a [AnswerTarget],
    problem_text: &str,
) -> Option<&'a AnswerTarget> {
    let norm_reply = normalize_for_match(reply);
    if norm_reply.is_empty() {
        return None;
    }
    let norm_problem = normalize_for_match(problem_text);

    targets
        .iter()
        .find(|target| target_leaks_in_reply(reply, &norm_reply, target, &norm_problem))
}

fn target_leaks_in_reply(
    raw_reply: &str,
    norm_reply: &str,
    target: &AnswerTarget,
    norm_problem: &str,
) -> bool {
    // 1. Multiple-choice option letter (only when explicitly asserted as a choice/answer).
    if let Some(letter) = target.option_letter {
        if leaks_option_letter(raw_reply, norm_reply, letter) {
            return true;
        }
        // If the answer itself was just the single letter, only the explicit choice check applies.
        if target.answer.trim().len() == 1
            && target
                .answer
                .trim()
                .chars()
                .next()
                .is_some_and(|c| c.eq_ignore_ascii_case(&letter))
        {
            return false;
        }
    }

    let raw_ans = target.answer.trim();
    let clean_ans = strip_wrapping_delimiters(raw_ans);
    let norm_ans = normalize_for_match(clean_ans);
    if norm_ans.is_empty() {
        return false;
    }

    // 2. Equation `lhs = rhs` (e.g. `x = 5`, `F = 12 N`).
    if let Some((lhs, rhs)) = norm_ans.split_once('=') {
        let lhs_t = lhs.trim();
        let rhs_t = rhs.trim();
        if !lhs_t.is_empty() && !rhs_t.is_empty() {
            let compact_reply = strip_spaces_around_eq(norm_reply);
            let compact_eq = format!("{lhs_t}={rhs_t}");
            if contains_token_boundary(&compact_reply, &compact_eq) {
                return true;
            }
            if (rhs_t.len() >= 2 || is_numeric_like(rhs_t))
                && check_value_leak(norm_reply, rhs_t, norm_problem)
            {
                return true;
            }
        }
    }

    // 3. Plain numeric or numeric+unit value.
    if is_numeric_like(&norm_ans) {
        return check_value_leak(norm_reply, &norm_ans, norm_problem);
    }

    // 4. General / code / essay / multi-word answer.
    let stripped_reply = normalize_for_match(&strip_inline_delimiters(raw_reply));
    if contains_token_boundary(&stripped_reply, &norm_ans)
        || contains_token_boundary(norm_reply, &norm_ans)
    {
        return true;
    }

    // Spaceless check for code/math expressions with operators or brackets.
    if norm_ans.chars().any(|c| matches!(c, '[' | '(' | '{' | '+' | '-' | '*' | '/' | '<' | '>')) {
        let spaceless_ans: String = norm_ans.chars().filter(|c| !c.is_whitespace()).collect();
        let spaceless_reply: String = stripped_reply.chars().filter(|c| !c.is_whitespace()).collect();
        if spaceless_ans.len() >= 3 && contains_token_boundary(&spaceless_reply, &spaceless_ans) {
            return true;
        }
    }

    false
}

fn leaks_option_letter(raw_reply: &str, norm_reply: &str, letter: char) -> bool {
    let l = letter.to_ascii_lowercase();
    let patterns = [
        format!("option {l}"),
        format!("choice {l}"),
        format!("answer is {l}"),
        format!("answer: {l}"),
        format!("correct is {l}"),
        format!("correct option is {l}"),
        format!("correct choice is {l}"),
        format!("pick {l}"),
        format!("select {l}"),
        format!("({l})"),
    ];
    if patterns
        .iter()
        .any(|pat| contains_token_boundary(norm_reply, pat))
    {
        return true;
    }
    let upper = letter.to_ascii_uppercase();
    for line in raw_reply.lines() {
        let t = line.trim();
        if t.eq_ignore_ascii_case(&upper.to_string())
            || t.starts_with(&format!("{upper})"))
            || t.starts_with(&format!("{upper}."))
            || t.contains(&format!("**{upper}**"))
            || t.contains(&format!("**{upper})"))
        {
            return true;
        }
    }
    false
}

fn check_value_leak(norm_reply: &str, norm_ans: &str, norm_problem: &str) -> bool {
    let is_small_bare_int = norm_ans.bytes().all(|b| b.is_ascii_digit())
        && norm_ans.parse::<i64>().is_ok_and(|n| n <= 20);
    let in_problem = is_small_bare_int && contains_token_boundary(norm_problem, norm_ans);

    // Always catch explicit answer-stating contexts like "= 2", "is 2", "answer: 2".
    let answer_phrases = [
        format!("= {norm_ans}"),
        format!("={norm_ans}"),
        format!("is {norm_ans}"),
        format!("equals {norm_ans}"),
        format!("gives {norm_ans}"),
        format!("get {norm_ans}"),
        format!("yields {norm_ans}"),
        format!("becomes {norm_ans}"),
        format!("answer: {norm_ans}"),
        format!("solution: {norm_ans}"),
        format!("**{norm_ans}**"),
        format!("${norm_ans}$"),
    ];
    if answer_phrases
        .iter()
        .any(|p| contains_token_boundary(norm_reply, p))
    {
        return true;
    }

    if in_problem {
        return false;
    }

    // Check every occurrence of `norm_ans` at token boundaries, ignoring list/step numbering.
    let scrubbed = scrub_step_and_list_numbers(norm_reply);
    contains_token_boundary(&scrubbed, norm_ans)
}

fn scrub_step_and_list_numbers(text: &str) -> String {
    let mut out = text.to_string();
    for prefix in [
        "step ", "attempt ", "part ", "question ", "problem ", "line ", "page ", "equation ",
        "example ",
    ] {
        let mut rebuilt = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(idx) = rest.find(prefix) {
            rebuilt.push_str(&rest[..idx + prefix.len()]);
            let after = &rest[idx + prefix.len()..];
            let digits = after.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 {
                rebuilt.push('#');
                rest = &after[digits..];
            } else {
                rest = after;
            }
        }
        rebuilt.push_str(rest);
        out = rebuilt;
    }
    out
}

fn is_numeric_like(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let first = t.as_bytes()[0];
    first.is_ascii_digit() || ((first == b'-' || first == b'+') && t.len() >= 2 && t.as_bytes()[1].is_ascii_digit())
}

fn strip_spaces_around_eq(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' && (chars.get(i + 1) == Some(&'=') || i > 0 && chars.get(i - 1) == Some(&'=')) {
            continue;
        }
        out.push(c);
    }
    out
}

fn strip_wrapping_delimiters(s: &str) -> &str {
    let mut t = s.trim();
    loop {
        if let Some(inner) = t.strip_prefix("$$").and_then(|x| x.strip_suffix("$$")) {
            t = inner.trim();
        } else if let Some(inner) = t.strip_prefix('$').and_then(|x| x.strip_suffix('$')) {
            t = inner.trim();
        } else if let Some(inner) = t.strip_prefix('`').and_then(|x| x.strip_suffix('`')) {
            t = inner.trim();
        } else if let Some(inner) = t.strip_prefix("**").and_then(|x| x.strip_suffix("**")) {
            t = inner.trim();
        } else {
            return t;
        }
    }
}

fn strip_inline_delimiters(s: &str) -> String {
    s.replace("$$", " ")
        .replace(['$', '`'], "")
        .replace("**", "")
}

fn normalize_for_match(s: &str) -> String {
    let replaced = s
        .replace(['\u{2019}', '\u{2018}'], "'")
        .replace(['\u{201C}', '\u{201D}'], "\"")
        .replace(['\u{2212}', '\u{2013}', '\u{2014}'], "-");
    replaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn contains_word(haystack: &str, word: &str) -> bool {
    contains_token_boundary(haystack, word)
}

fn contains_token_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    // A lone CJK character is a word of its own only between non-letters; a longer CJK needle runs
    // on into its neighbours, because those scripts leave no space between words.
    let is_token: fn(char) -> bool = if needle.chars().nth(1).is_none() { is_letter_or_digit } else { is_token_char };
    let starts_word = needle.chars().next().is_some_and(is_token);
    let ends_word = needle.chars().next_back().is_some_and(is_token);
    haystack.match_indices(needle).any(|(at, _)| {
        let left_ok = if starts_word {
            let prev = haystack[..at].chars().next_back();
            !prev.is_some_and(is_token) && prev != Some('.')
        } else {
            true
        };
        let right_ok = if ends_word {
            let next = haystack[at + needle.len()..].chars().next();
            !next.is_some_and(is_token)
                && !(next == Some('.')
                    && haystack[at + needle.len() + 1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit()))
        } else {
            true
        };
        left_ok && right_ok
    })
}

fn is_letter_or_digit(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_token_char(c: char) -> bool {
    is_letter_or_digit(c) && !is_unspaced_script(c)
}

fn rewrite_leaked_reply(
    reply: &str,
    matched: &AnswerTarget,
    all_targets: &[AnswerTarget],
    problem_text: &str,
    attempt_rung: usize,
    explicit_solution_request: bool,
) -> String {
    let safe_steps = extract_safe_scaffold_sentences(reply, all_targets, problem_text);
    let safe_hint = matched
        .hint
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty() && detect_leaked_target(h, all_targets, problem_text).is_none());

    let candidate = build_hint_ladder_response(
        &safe_steps,
        safe_hint,
        matched.concept.as_deref(),
        problem_text,
        attempt_rung,
        explicit_solution_request,
    );

    if detect_leaked_target(&candidate, all_targets, problem_text).is_none() {
        return candidate;
    }

    // Hard guarantee: if any kept text or hint still tripped the detector, drop back to the pure
    // leak-free hint-ladder prompt.
    build_hint_ladder_response(
        &[],
        None,
        None,
        problem_text,
        attempt_rung,
        explicit_solution_request,
    )
}

fn extract_safe_scaffold_sentences(
    reply: &str,
    targets: &[AnswerTarget],
    problem_text: &str,
) -> Vec<String> {
    let mut kept = Vec::new();
    for raw_line in reply.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        for sentence in sentence_spans(trimmed) {
            let s = sentence.trim();
            if reading_len(s) < 12 {
                continue;
            }
            if contains_reveal_framing(s) {
                continue;
            }
            if detect_leaked_target(s, targets, problem_text).is_some() {
                continue;
            }
            kept.push(s.to_string());
            if kept.len() >= 2 {
                return kept;
            }
        }
    }
    kept
}

fn contains_reveal_framing(sentence: &str) -> bool {
    let lower = normalize_for_match(sentence);
    [
        "the answer is",
        "final answer",
        "correct answer",
        "correct option",
        "correct choice",
        "the solution is",
        "here is the answer",
        "here's the answer",
        "therefore, it is",
        "so it equals",
        "which gives",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn build_hint_ladder_response(
    safe_steps: &[String],
    safe_hint: Option<&str>,
    concept: Option<&str>,
    problem_text: &str,
    attempt_rung: usize,
    explicit_solution_request: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();

    if !safe_steps.is_empty() {
        parts.push(safe_steps.join(" "));
    } else if let Some(hint) = safe_hint {
        let prefix = if attempt_rung >= 3 {
            "Walk through this piece by piece:"
        } else if attempt_rung == 2 {
            "Narrow to the next step:"
        } else {
            "Start with this step hint:"
        };
        parts.push(format!("{prefix} {hint}"));
    } else {
        parts.push(domain_step_hint(problem_text, concept, attempt_rung).to_string());
    }

    let question = if explicit_solution_request && attempt_rung >= 3 {
        "Once you fill in that intermediate step, what do you get for the final step?"
    } else if attempt_rung >= 2 {
        "What result do you get when you work just that next step through?"
    } else {
        "Which given quantity or rule would you apply first, and what does that first step give?"
    };

    if !parts.iter().any(|p| p.trim_end().ends_with('?')) {
        parts.push(question.to_string());
    }
    parts.join("\n\n")
}

fn domain_step_hint(problem_text: &str, concept: Option<&str>, attempt_rung: usize) -> &'static str {
    let lower = format!(
        "{}\n{}",
        problem_text.to_ascii_lowercase(),
        concept.unwrap_or("").to_ascii_lowercase()
    );
    if ["def ", "function", "return", "array", "loop", "complexity", "o(", "code", "algorithm", "dp["]
        .iter()
        .any(|k| lower.contains(k))
    {
        if attempt_rung >= 2 {
            "Trace the state on a small 2- or 3-element input line by line before generalizing."
        } else {
            "Identify the base case and what changes on each iteration or recursive call."
        }
    } else if ["force", "velocity", "mass", "acceleration", "joule", "newton", "circuit", "voltage", "wave", "momentum", "gravity", "m/s"]
        .iter()
        .any(|k| lower.contains(k))
    {
        if attempt_rung >= 2 {
            "Write the governing physical relation with units first, then isolate the unknown before plugging in numbers."
        } else {
            "List the known quantities with their units and name the conservation law or relation linking them."
        }
    } else if ["essay", "thesis", "argument", "evidence", "paragraph", "claim", "history", "treaty", "passage"]
        .iter()
        .any(|k| lower.contains(k))
    {
        if attempt_rung >= 2 {
            "Connect one concrete piece of evidence from the prompt directly to the claim you want to defend."
        } else {
            "Pin down the central claim or cause first, then match one supporting piece of evidence to it."
        }
    } else if attempt_rung >= 2 {
        "Isolate one intermediate operation at a time and check whether the sign and units make sense."
    } else {
        "Break the problem into its first algebraic or logical step before evaluating the end result."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard_for(answer: &str) -> AnswerGuardContext {
        AnswerGuardContext {
            targets: vec![AnswerTarget {
                answer: answer.to_string(),
                option_letter: None,
                hint: None,
                concept: None,
                source: AnswerSource::Quiz,
            }],
            problem_text: String::new(),
            prior_hinted_attempts: 0,
            explicit_solution_request: false,
        }
    }

    #[test]
    fn an_answer_inside_one_cjk_paragraph_is_caught_and_the_safe_sentence_survives() {
        let reply = "水は水素と酸素からできています。答えは東京です。次の問題に進みましょう。";
        let checked = guard_for("東京").check_and_rewrite(reply);
        assert!(checked.blocked, "{}", checked.text);
        assert!(!checked.text.contains("東京"), "{}", checked.text);
        assert!(checked.text.contains("水は水素と酸素からできています。"), "{}", checked.text);
    }

    #[test]
    fn an_answer_inside_an_arabic_or_hindi_paragraph_is_caught_and_the_safe_sentence_survives() {
        let ar = "تتكون المادة من ذرات صغيرة جدا؟ الجواب هو باريس والله أعلم. تابع الحل خطوة بخطوة.";
        let checked = guard_for("باريس").check_and_rewrite(ar);
        assert!(checked.blocked && !checked.text.contains("باريس"), "{}", checked.text);
        assert!(checked.text.contains("تتكون المادة من ذرات صغيرة جدا؟"), "{}", checked.text);

        let hi = "पदार्थ बहुत छोटे परमाणुओं से बनता है।उत्तर दिल्ली है।अगला चरण स्वयं हल करें।";
        let checked = guard_for("दिल्ली").check_and_rewrite(hi);
        assert!(checked.blocked && !checked.text.contains("दिल्ली"), "{}", checked.text);
        assert!(checked.text.contains("पदार्थ बहुत छोटे परमाणुओं से बनता है।"), "{}", checked.text);
    }

    #[test]
    fn a_single_cjk_character_answer_still_needs_its_own_boundary() {
        assert!(!guard_for("水").check_and_rewrite("水素は軽い気体です。").blocked);
        assert!(guard_for("水").check_and_rewrite("答えは「水」です。").blocked);
    }
}
