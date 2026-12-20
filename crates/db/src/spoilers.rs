//! Single spoiler-stripping boundary for study payloads exposed to external agents and MCP
//! tools. Ensures answer keys, flashcard backs, misconception corrections, solutions, and
//! unrevealed explanations never leak to the learner or an unprivileged caller regardless of
//! JSON key casing (`snake_case`, `camelCase`, `PascalCase`, `kebab-case`, `SCREAMING_SNAKE`).

use protocol::types::Flashcard;
use serde_json::Value;

use crate::misconceptions::Misconception;

/// Canonical normalized keys (ASCII lowercase, `_`/`-`/whitespace stripped) that are ALWAYS
/// removed from JSON study payloads regardless of reveal state or casing.
///
/// Covers:
/// - Flashcards: `back`, `cardBack`, `card_back`
/// - Misconceptions: `correction`
/// - Quizzes / exams / traps: `answer`, `answerKey`, `answer_key`, `correctAnswer`,
///   `correct_answer`, `correctIndex`, `correct_index`, `correctOption`, `correct_option`,
///   `correctChoice`, `correct_choice`, `expectedAnswer`, `expected_answer`, `modelAnswer`,
///   `model_answer`, `isTrap`, `is_trap`
/// - Worked solutions: `solution`, `solutions`
pub const SPOILER_KEYS: &[&str] = &[
    "back",
    "cardback",
    "correction",
    "answer",
    "answerkey",
    "correctanswer",
    "correctindex",
    "correctoption",
    "correctchoice",
    "expectedanswer",
    "modelanswer",
    "solution",
    "solutions",
    "istrap",
];

/// Canonical normalized keys that are stripped from an object UNLESS that object explicitly
/// carries a boolean `revealed: true` (or `isRevealed: true` / `is_revealed: true`) flag.
pub const UNREVEALED_SPOILER_KEYS: &[&str] = &["why"];

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| !matches!(c, '_' | '-') && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Returns `true` if `key` (in any casing or separator style) names an unconditional spoiler field.
pub fn is_spoiler_key(key: &str) -> bool {
    let norm = normalize_key(key);
    SPOILER_KEYS.contains(&norm.as_str())
}

/// Returns `true` if `key` (in any casing or separator style) names a field stripped while unrevealed.
pub fn is_unrevealed_spoiler_key(key: &str) -> bool {
    let norm = normalize_key(key);
    UNREVEALED_SPOILER_KEYS.contains(&norm.as_str())
}

fn object_is_revealed(map: &serde_json::Map<String, Value>) -> bool {
    map.iter().any(|(k, v)| {
        matches!(normalize_key(k).as_str(), "revealed" | "isrevealed") && v == &Value::Bool(true)
    })
}

fn is_flashcard_search_hit(map: &serde_json::Map<String, Value>) -> bool {
    map.iter().any(|(k, v)| {
        normalize_key(k) == "hittype"
            && v.as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("flashcard"))
    })
}

/// Recursively removes spoiler fields from `value` in place.
///
/// - Unconditionally strips every key matching [`SPOILER_KEYS`] regardless of casing or depth
///   (including `flashcards[].back`, `misconceptions[].correction`, `answer`, `answerKey`,
///   `correct_index`, `solution`, etc.).
/// - Strips keys matching [`UNREVEALED_SPOILER_KEYS`] (`why`) unless the enclosing object
///   explicitly sets `revealed: true` (or `isRevealed: true` / `is_revealed: true`).
/// - Strips `snippet` on flashcard search hits (`hitType == "flashcard"`) so card backs cannot
///   leak through FTS excerpts, while leaving non-flashcard snippets intact.
pub fn strip_spoilers_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let revealed = object_is_revealed(map);
            let flashcard_hit = is_flashcard_search_hit(map);

            map.retain(|k, _| {
                let norm = normalize_key(k);
                if SPOILER_KEYS.contains(&norm.as_str()) {
                    return false;
                }
                if !revealed && UNREVEALED_SPOILER_KEYS.contains(&norm.as_str()) {
                    return false;
                }
                if flashcard_hit && norm == "snippet" {
                    return false;
                }
                true
            });

            for child in map.values_mut() {
                strip_spoilers_value(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_spoilers_value(item);
            }
        }
        _ => {}
    }
}

/// Returns `card` with its `back` cleared so flashcard answers are never exposed.
pub fn strip_flashcard_back(mut card: Flashcard) -> Flashcard {
    card.back.clear();
    card
}

/// Returns `misconception` with its `correction` cleared so diagnostic answers are never exposed.
pub fn strip_misconception_correction(mut misconception: Misconception) -> Misconception {
    misconception.correction.clear();
    misconception
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn strips_nested_flashcards_misconceptions_and_all_casing_variants() {
        let mut payload = json!({
            "explainerId": "exp-1",
            "title": "Newton's Second Law",
            "answerLength": "concise",
            "background": "mechanics",
            "feedback": "keep going",
            "flashcards": [
                {
                    "id": "fc-1",
                    "front": "State F = ?",
                    "back": "m * a",
                    "hint": "mass times acceleration"
                },
                {
                    "id": "fc-2",
                    "front": "Unit of force?",
                    "BACK": "Newton (N)",
                    "card_back": "kg m/s^2"
                }
            ],
            "misconceptions": [
                {
                    "id": "m-1",
                    "concept": "inertia",
                    "wrongBelief": "force is needed to maintain constant velocity",
                    "correction": "zero net force maintains constant velocity"
                },
                {
                    "id": "m-2",
                    "concept": "gravity",
                    "Correction": "all objects accelerate equally in vacuum"
                }
            ],
            "quiz": [
                {
                    "q": "Net force when v is constant?",
                    "options": [
                        { "text": "0 N", "isTrap": false },
                        { "text": "mg", "is_trap": true }
                    ],
                    "answer": 0,
                    "answerKey": "A",
                    "answer_key": "0",
                    "Answer-Key": "A",
                    "correct_index": 0,
                    "correctIndex": 0,
                    "CorrectAnswer": "0 N",
                    "expected_answer": "0 N",
                    "modelAnswer": "0 N",
                    "solution": "a = dv/dt = 0 => F = ma = 0",
                    "SOLUTIONS": ["0 N"],
                    "why": "acceleration is zero"
                }
            ]
        });

        strip_spoilers_value(&mut payload);

        // Benign fields remain untouched.
        assert_eq!(payload["explainerId"], "exp-1");
        assert_eq!(payload["answerLength"], "concise");
        assert_eq!(payload["background"], "mechanics");
        assert_eq!(payload["feedback"], "keep going");

        // Flashcards: front & hint kept, all back variants stripped.
        assert_eq!(payload["flashcards"][0]["front"], "State F = ?");
        assert_eq!(payload["flashcards"][0]["hint"], "mass times acceleration");
        assert!(payload["flashcards"][0].get("back").is_none());
        assert!(payload["flashcards"][1].get("BACK").is_none());
        assert!(payload["flashcards"][1].get("card_back").is_none());

        // Misconceptions: wrongBelief kept, correction stripped regardless of casing.
        assert_eq!(
            payload["misconceptions"][0]["wrongBelief"],
            "force is needed to maintain constant velocity"
        );
        assert!(payload["misconceptions"][0].get("correction").is_none());
        assert!(payload["misconceptions"][1].get("Correction").is_none());

        // Quiz: prompt & option text kept, every answer/solution/trap/unrevealed-why field stripped.
        let q = &payload["quiz"][0];
        assert_eq!(q["q"], "Net force when v is constant?");
        assert_eq!(q["options"][0]["text"], "0 N");
        assert!(q["options"][0].get("isTrap").is_none());
        assert!(q["options"][1].get("is_trap").is_none());
        for forbidden in [
            "answer",
            "answerKey",
            "answer_key",
            "Answer-Key",
            "correct_index",
            "correctIndex",
            "CorrectAnswer",
            "expected_answer",
            "modelAnswer",
            "solution",
            "SOLUTIONS",
            "why",
        ] {
            assert!(
                q.get(forbidden).is_none(),
                "spoiler field '{forbidden}' leaked"
            );
        }
    }

    #[test]
    fn why_is_stripped_when_unrevealed_and_preserved_only_when_revealed() {
        let mut payload = json!({
            "steps": [
                {
                    "prompt": "Step 1",
                    "why": "Hidden rationale",
                    "answer": "42"
                },
                {
                    "prompt": "Step 2",
                    "revealed": false,
                    "Why": "Still hidden"
                },
                {
                    "prompt": "Step 3",
                    "revealed": true,
                    "why": "Visible after reveal",
                    "back": "still never leaked even when revealed"
                },
                {
                    "prompt": "Step 4",
                    "isRevealed": true,
                    "WHY": "Also visible after camelCase reveal"
                }
            ]
        });

        strip_spoilers_value(&mut payload);

        assert!(payload["steps"][0].get("why").is_none());
        assert!(payload["steps"][0].get("answer").is_none());
        assert!(payload["steps"][1].get("Why").is_none());
        assert_eq!(payload["steps"][2]["why"], "Visible after reveal");
        assert!(payload["steps"][2].get("back").is_none());
        assert_eq!(
            payload["steps"][3]["WHY"],
            "Also visible after camelCase reveal"
        );
    }

    #[test]
    fn flashcard_search_hit_strips_snippet_while_explainer_hit_keeps_it() {
        let mut hits = json!([
            {
                "hitType": "flashcard",
                "title": "Powerhouse of the cell?",
                "snippet": "Mitochondria produce ATP"
            },
            {
                "hitType": "explainer",
                "title": "Cellular Respiration",
                "snippet": "Overview of glycolysis and Krebs cycle"
            }
        ]);

        strip_spoilers_value(&mut hits);

        assert!(hits[0].get("snippet").is_none());
        assert_eq!(hits[0]["title"], "Powerhouse of the cell?");
        assert_eq!(hits[1]["snippet"], "Overview of glycolysis and Krebs cycle");
    }

    #[test]
    fn typed_helpers_clear_flashcard_back_and_misconception_correction() {
        let card = Flashcard {
            id: "c1".into(),
            explainer_id: "e1".into(),
            explainer_title: Some("Bio".into()),
            front: "What produces ATP?".into(),
            back: "Mitochondria".into(),
            hint: Some("Organelle".into()),
            ease_factor: 2.5,
            interval_days: 1,
            repetitions: 0,
            lapses: 0,
            due_at: 100,
            last_reviewed_at: None,
        };
        let stripped_card = strip_flashcard_back(card);
        assert_eq!(stripped_card.front, "What produces ATP?");
        assert_eq!(stripped_card.hint.as_deref(), Some("Organelle"));
        assert!(stripped_card.back.is_empty());

        let misc = Misconception {
            id: "m1".into(),
            explainer_id: "e1".into(),
            concept: "momentum".into(),
            wrong_belief: "heavier objects always fall faster".into(),
            correction: "gravitational acceleration is independent of mass".into(),
            hits: 2,
            last_hit_at: 200,
            resolved_at: None,
        };
        let stripped_misc = strip_misconception_correction(misc);
        assert_eq!(stripped_misc.concept, "momentum");
        assert_eq!(
            stripped_misc.wrong_belief,
            "heavier objects always fall faster"
        );
        assert!(stripped_misc.correction.is_empty());
    }
}
