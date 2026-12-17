//! The one quiz question and flashcard normalizer. Models write questions in many shapes
//! (`q`/`prompt`/`question`, `options`/`choices`/`answers`, an index, a letter, the option text or a
//! `correct` flag on an option); every tool, the sanitizer, the saved-quiz reader and the Practice
//! Exam accept the same ones here and emit the canonical `{q, options, answer, explanation, concept}`.

use serde_json::{json, Value};

use crate::escape::escape_script_json;
use crate::markup::{attr_value, decode_entities, extract_blocks, inner_text, parse_json};

/// What the learner sees in the canonical `<didactum-quiz>` array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuizQuestion {
    pub q: String,
    pub options: Vec<String>,
    /// 0-based index into `options`.
    pub answer: usize,
    pub explanation: String,
    pub concept: String,
}

impl QuizQuestion {
    pub fn to_json(&self) -> Value {
        json!({
            "q": self.q,
            "options": self.options,
            "answer": self.answer,
            "explanation": self.explanation,
            "concept": self.concept,
        })
    }
}

/// A flashcard in its canonical shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub front: String,
    pub back: String,
    pub hint: Option<String>,
}

impl Card {
    pub fn to_json(&self) -> Value {
        let mut card = json!({ "front": self.front, "back": self.back });
        if let Some(hint) = &self.hint {
            card["hint"] = Value::String(hint.clone());
        }
        card
    }
}

/// The `<script type="application/json">` element a kit widget reads its items from.
pub fn json_script(items: &[Value]) -> String {
    let raw = serde_json::to_string(items).unwrap_or_else(|_| "[]".to_string());
    format!("<script type=\"application/json\">{}</script>", escape_script_json(&raw))
}

/// [`json_script`] over a list of questions.
pub fn quiz_json_script(questions: &[QuizQuestion]) -> String {
    json_script(&questions.iter().map(QuizQuestion::to_json).collect::<Vec<_>>())
}

/// A bare array, or an object wrapping one under one of `keys` (`{"questions":[...]}`).
pub fn unwrap_items(
    value: Value,
    keys: &[&str],
    element: &str,
    notes: &mut Vec<String>,
) -> Result<Vec<Value>, String> {
    match value {
        Value::Array(items) => Ok(items),
        Value::Object(map) => {
            for key in keys {
                if let Some(Value::Array(items)) = map.get(*key) {
                    notes.push(format!("{element}: unwrapped {{\"{key}\":[...]}} into a bare JSON array"));
                    return Ok(items.clone());
                }
            }
            if let Some(Value::Array(items)) = map.values().find(|v| v.is_array()) {
                notes.push(format!("{element}: unwrapped a wrapper object into a bare JSON array"));
                return Ok(items.clone());
            }
            Ok(vec![Value::Object(map)])
        }
        _ => Err("expected a JSON array".to_string()),
    }
}

pub fn first_text(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match obj.get(*k)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

fn option_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Object(map) => first_text(map, &["text", "label", "value", "option", "content", "choice"]),
        _ => None,
    }
}

pub fn resolve_answer(raw: &Value, options: &[String]) -> Option<usize> {
    match raw {
        Value::Number(n) => n.as_u64().map(|v| v as usize).or_else(|| {
            n.as_f64().filter(|f| f.fract() == 0.0 && *f >= 0.0).map(|f| f as usize)
        }),
        Value::String(s) => {
            let wanted = s.trim();
            if let Some(idx) = options.iter().position(|o| o.eq_ignore_ascii_case(wanted)) {
                return Some(idx);
            }
            if !wanted.is_empty() && wanted.bytes().all(|b| b.is_ascii_digit()) {
                return wanted.parse().ok();
            }
            let mut chars = wanted.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => {
                    Some((c.to_ascii_uppercase() as u8 - b'A') as usize)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// One question in any shape a model writes. `Err` is a problem phrase that completes
/// "question 3 <problem>".
pub fn normalize_question(item: &Value) -> Result<QuizQuestion, String> {
    let fail = |problem: &str| problem.to_string();
    let Some(obj) = item.as_object() else {
        return Err(fail("is not an object"));
    };
    let q = first_text(obj, &["q", "prompt", "question", "text"])
        .ok_or_else(|| fail("has no question text (\"q\")"))?;
    let raw_options = ["options", "choices", "answers"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_array))
        .ok_or_else(|| fail("has no \"options\" array"))?;
    let mut options = Vec::new();
    let mut flagged = None;
    for raw in raw_options {
        let Some(text) = option_text(raw).filter(|t| !t.is_empty()) else {
            continue;
        };
        if raw.get("correct").or_else(|| raw.get("isCorrect")).and_then(Value::as_bool) == Some(true) {
            flagged = Some(options.len());
        }
        options.push(text);
    }
    if options.len() < 2 {
        return Err(fail("needs at least 2 options"));
    }
    let answer = ["answer", "correctIndex", "correct_index", "correct", "correctAnswer", "correct_answer", "answerIndex"]
        .iter()
        .find_map(|k| obj.get(*k))
        .and_then(|raw| resolve_answer(raw, &options))
        .or(flagged)
        .ok_or_else(|| fail("has no \"answer\" matching one of its options"))?;
    if answer >= options.len() {
        return Err(fail(&format!(
            "has answer {answer} but only {} options (answer is 0-based)",
            options.len()
        )));
    }
    Ok(QuizQuestion {
        q,
        options,
        answer,
        explanation: first_text(obj, &["explanation", "rationale", "why"]).unwrap_or_default(),
        concept: first_text(obj, &["concept", "topic", "tag"]).unwrap_or_default(),
    })
}

/// One flashcard in any shape a model writes. `Err` completes "card 3 <problem>".
pub fn normalize_card(item: &Value) -> Result<Card, String> {
    let Some(obj) = item.as_object() else {
        return Err("is not an object".to_string());
    };
    let front = first_text(obj, &["front", "question", "term", "q", "prompt"])
        .ok_or_else(|| "has no \"front\"".to_string())?;
    let back = first_text(obj, &["back", "answer", "definition", "a", "explanation"])
        .ok_or_else(|| "has no \"back\"".to_string())?;
    Ok(Card { front, back, hint: first_text(obj, &["hint"]) })
}

/// The question items of one `<didactum-quiz>`: JSON in `data-questions`/`questions` or its first JSON
/// script (bare or wrapped), else inline `<question>`/`<choice>` markup. `Err` is a parse problem.
pub fn quiz_items(
    attrs: &[crate::markup::Attr],
    inner: &str,
    notes: &mut Vec<String>,
) -> Result<Vec<Value>, String> {
    match json_source(attrs, &["data-questions", "questions"], inner) {
        Some(raw) => {
            let value = parse_json(&raw).map_err(|e| format!("JSON is unparseable ({e})"))?;
            unwrap_items(value, &["questions", "items", "quiz"], "didactum-quiz", notes)
        }
        None => {
            let items = inline_questions(inner);
            if !items.is_empty() {
                notes.push("didactum-quiz: converted inline <question>/<choice> markup to a JSON array".to_string());
            }
            Ok(items)
        }
    }
}

/// The card items of one `<didactum-flashcards>`, like [`quiz_items`].
pub fn card_items(
    attrs: &[crate::markup::Attr],
    inner: &str,
    notes: &mut Vec<String>,
) -> Result<Vec<Value>, String> {
    match json_source(attrs, &["data-cards", "cards"], inner) {
        Some(raw) => {
            let value = parse_json(&raw).map_err(|e| format!("JSON is unparseable ({e})"))?;
            unwrap_items(value, &["cards", "flashcards", "items"], "didactum-flashcards", notes)
        }
        None => {
            let items = inline_cards(inner);
            if !items.is_empty() {
                notes.push("didactum-flashcards: converted inline <card> markup to a JSON array".to_string());
            }
            Ok(items)
        }
    }
}

/// The JSON a kit element carries: `data-<attr>` or its first `<script type="application/json">`.
pub fn json_source(attrs: &[crate::markup::Attr], attr_names: &[&str], inner: &str) -> Option<String> {
    if let Some(value) = attr_value(attrs, attr_names) {
        if !value.trim().is_empty() {
            return Some(decode_entities(value));
        }
    }
    let (scripts, _) = extract_blocks(inner, &["script"]);
    scripts
        .into_iter()
        .find(|b| attr_value(&b.attrs, &["type"]).is_some_and(|t| t.to_ascii_lowercase().contains("json")))
        .map(|b| b.inner.to_string())
        .filter(|raw| !raw.trim().is_empty())
}

/// Every valid question of every `<didactum-quiz>` in a page, in any shape the sanitizer accepts.
/// Questions that cannot be normalized are skipped.
pub fn saved_questions(html: &str) -> Vec<QuizQuestion> {
    let (quizzes, _) = extract_blocks(html, &["didactum-quiz"]);
    let mut notes = Vec::new();
    quizzes
        .iter()
        .flat_map(|quiz| quiz_items(&quiz.attrs, quiz.inner, &mut notes).unwrap_or_default())
        .filter_map(|item| normalize_question(&item).ok())
        .collect()
}

pub fn inline_questions(inner: &str) -> Vec<Value> {
    let (questions, _) = extract_blocks(inner, &["question"]);
    questions
        .into_iter()
        .map(|question| {
            let (parts, loose) = extract_blocks(
                question.inner,
                &["choice", "option", "li", "explanation", "prompt", "p", "q"],
            );
            let mut options = Vec::new();
            let mut flagged = None;
            let mut explanation = None;
            let mut prompt = None;
            for part in &parts {
                let text = inner_text(part.inner);
                match part.name.as_str() {
                    "choice" | "option" | "li" => {
                        let marked = ["correct", "data-correct"]
                            .iter()
                            .any(|n| part.attrs.iter().any(|a| a.name.eq_ignore_ascii_case(n)));
                        if marked {
                            flagged = Some(options.len());
                        }
                        options.push(text);
                    }
                    "explanation" => explanation = Some(text),
                    _ => prompt = prompt.or(Some(text)),
                }
            }
            let attrs = &question.attrs;
            let answer = match (attr_value(attrs, &["data-answer", "answer", "correct"]), flagged) {
                (Some(value), _) => Value::String(decode_entities(value)),
                (None, Some(idx)) => json!(idx),
                (None, None) => Value::Null,
            };
            json!({
                "q": attr_value(attrs, &["data-q", "prompt", "q"]).map(decode_entities)
                    .or(prompt)
                    .unwrap_or_else(|| inner_text(&loose)),
                "options": options,
                "answer": answer,
                "explanation": attr_value(attrs, &["data-explanation", "explanation"]).map(decode_entities)
                    .or(explanation).unwrap_or_default(),
                "concept": attr_value(attrs, &["data-concept", "concept"]).map(decode_entities).unwrap_or_default(),
            })
        })
        .collect()
}

pub fn inline_cards(inner: &str) -> Vec<Value> {
    let (cards, _) = extract_blocks(inner, &["card"]);
    cards
        .into_iter()
        .map(|card| {
            let (parts, _) = extract_blocks(card.inner, &["front", "back", "hint"]);
            let part = |name: &str, attr: &str| {
                parts
                    .iter()
                    .find(|p| p.name == name)
                    .map(|p| inner_text(p.inner))
                    .or_else(|| attr_value(&card.attrs, &[attr]).map(decode_entities))
                    .unwrap_or_default()
            };
            json!({
                "front": part("front", "front"),
                "back": part("back", "back"),
                "hint": part("hint", "hint"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_answer_shape_lands_on_the_same_index() {
        for answer in [json!(1), json!("B"), json!("b"), json!("beta"), json!("1"), json!(1.0)] {
            let q = normalize_question(&json!({"prompt": "Q?", "choices": ["alpha", "beta", "gamma"], "correctIndex": answer}));
            assert_eq!(q.unwrap().answer, 1, "{answer}");
        }
        let flagged = json!({"question": "Q?", "options": [{"text": "x"}, {"label": "y", "correct": true}]});
        assert_eq!(normalize_question(&flagged).unwrap().answer, 1);
        assert!(normalize_question(&json!({"q": "Q?", "options": ["x", "y"], "answer": 2})).unwrap_err().contains("only 2 options"));
    }

    #[test]
    fn a_saved_quiz_is_read_in_any_shape_the_sanitizer_accepts() {
        let html = r#"<didactum-quiz><script type="application/json">{"questions":[{"prompt":"A?","choices":["x","y"],"correct":"y","topic":"t"},{"q":"bad"}]}</script></didactum-quiz>
            <didactum-quiz><question data-answer="B">Inline?<choice>one</choice><choice>two</choice></question></didactum-quiz>"#;
        let got = saved_questions(html);
        assert_eq!((got.len(), got[0].answer, got[0].concept.as_str()), (2, 1, "t"));
        assert_eq!((got[1].q.as_str(), got[1].answer), ("Inline?", 1));
    }
}
