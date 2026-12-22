//! Per-conversation lesson arc: the planned sequence of steps, what is made, what the learner
//! finished, and the single imperative `NOW:` line computed in Rust for the Tier-2 tail.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VALID_PURPOSES: &[&str] = &["explore", "explain", "practise", "check", "keep"];

pub const VALID_ARC_KINDS: &[&str] = &[
    "board",
    "explainer",
    "lesson",
    "slideshow",
    "notebook",
    "quiz",
    "test",
    "flashcards",
    "cheatsheet",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArcStep {
    pub purpose: String,
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<String>,
    #[serde(default)]
    pub auto: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arc {
    pub goal: String,
    pub steps: Vec<ArcStep>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub continued: u8,
    #[serde(default)]
    pub closed: bool,
}

impl Arc {
    /// Build a new `Arc` from a `plan` tool call's arguments.
    ///
    /// Keeps every step of `previous` that is already made or done, then appends the new steps.
    /// Returns a concise repair message (`Err`) if the plan has fewer than 2 or more than 6 new
    /// steps, or any step has an invalid purpose, kind, or empty title.
    ///
    /// Per Ruling 16, adjacent steps may share a kind when the purpose calls for it (for example,
    /// a notebook to explain followed by a notebook to practise).
    pub fn from_plan(args: &Value, previous: Option<&Arc>) -> Result<Arc, String> {
        let goal = args
            .get("goal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "Missing `goal`. Pass a short goal describing what the learner will be able to do."
                    .to_string()
            })?
            .to_string();

        let raw_steps = args
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                "Missing `steps` array. Pass 2 to 6 steps, each with `purpose`, `kind`, and `title`."
                    .to_string()
            })?;

        if raw_steps.len() < 2 || raw_steps.len() > 6 {
            return Err(format!(
                "A plan needs 2 to 6 steps (got {}). Trim or add steps so the lesson has a clear arc.",
                raw_steps.len()
            ));
        }

        let mut new_steps = Vec::with_capacity(raw_steps.len());
        for (idx, raw) in raw_steps.iter().enumerate() {
            let n = idx + 1;
            let purpose = raw
                .get("purpose")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| VALID_PURPOSES.contains(&s.as_str()))
                .ok_or_else(|| {
                    format!(
                        "Step {n} has an invalid `purpose`. Choose one of: {}.",
                        VALID_PURPOSES.join(", ")
                    )
                })?;

            let kind = raw
                .get("kind")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| VALID_ARC_KINDS.contains(&s.as_str()))
                .ok_or_else(|| {
                    format!(
                        "Step {n} has an invalid `kind`. Choose one of: {}.",
                        VALID_ARC_KINDS.join(", ")
                    )
                })?;

            let title = raw
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Step {n} is missing a non-empty `title`."))?
                .to_string();

            new_steps.push(ArcStep {
                purpose,
                kind,
                title,
                artifact_id: None,
                done: None,
                auto: false,
            });
        }

        let mut steps = Vec::new();
        let continued = if let Some(prev) = previous {
            for s in &prev.steps {
                if s.artifact_id.is_some() || s.done.is_some() {
                    steps.push(s.clone());
                }
            }
            prev.continued
        } else {
            0
        };
        steps.extend(new_steps);

        Ok(Arc {
            goal,
            steps,
            paused: false,
            continued,
            closed: false,
        })
    }

    /// Record that `step` (0-based index) has been built with `artifact_id`.
    pub fn mark_made(&mut self, step: usize, artifact_id: impl Into<String>) {
        if let Some(s) = self.steps.get_mut(step) {
            s.artifact_id = Some(artifact_id.into());
        }
    }

    /// Record learner completion evidence for the step whose `artifact_id` matches.
    /// Returns `true` if a step matched.
    pub fn mark_done(&mut self, artifact_id: &str, evidence: impl Into<String>) -> bool {
        let evidence = evidence.into();
        if let Some(s) = self
            .steps
            .iter_mut()
            .rev()
            .find(|s| s.artifact_id.as_deref() == Some(artifact_id))
        {
            s.done = Some(evidence);
            return true;
        }
        false
    }

    /// Record learner completion evidence for the current made-but-unfinished `board` step.
    /// Returns `true` if a board step matched.
    pub fn mark_board_done(&mut self, evidence: impl Into<String>) -> bool {
        let evidence = evidence.into();
        if let Some(s) = self
            .steps
            .iter_mut()
            .find(|s| s.kind == "board" && s.artifact_id.is_some() && s.done.is_none())
        {
            s.done = Some(evidence);
            return true;
        }
        false
    }

    /// Index (0-based) of the first step not yet made or finished.
    pub fn next_unmade(&self) -> Option<usize> {
        self.steps
            .iter()
            .position(|s| s.artifact_id.is_none() && s.done.is_none())
    }

    /// Index (0-based) of the finished step that may trigger an automatic continuation turn.
    ///
    /// Refuses unless:
    /// - the learner has not paused (`!self.paused`),
    /// - fewer than `steps.len() - 1` continuations have run,
    /// - there is a next unmade step whose predecessor is finished (`done.is_some()`),
    /// - and no continuation has fired for that finished step (`!step.auto`).
    pub fn may_continue(&self) -> Option<usize> {
        if self.paused { return None; }
        if self.steps.len() < 2 || usize::from(self.continued) >= self.steps.len() - 1 {
            return None;
        }
        let next = self.next_unmade()?;
        let prev = next.checked_sub(1)?;
        let step = self.steps.get(prev)?;
        if step.auto { return None; }
        step.done.as_ref()?;
        Some(prev)
    }

    /// True when every planned step has completion evidence recorded.
    pub fn is_finished(&self) -> bool {
        !self.steps.is_empty() && self.steps.iter().all(|s| s.done.is_some())
    }

    /// Marks a finished arc as closed once its closing turn has been delivered so subsequent
    /// acknowledgements do not trigger a duplicate closing summary.
    pub fn mark_closed_if_finished(&mut self) -> bool {
        if self.is_finished() && !self.closed {
            self.closed = true;
            return true;
        }
        false
    }

    /// Computes the single imperative `NOW:` line for this arc state (T11).
    pub fn now_line(&self) -> String {
        if self.paused {
            let n = self
                .next_unmade()
                .map(|i| i + 1)
                .unwrap_or_else(|| self.steps.len().max(1));
            return format!(
                "NOW: They stopped you. Answer what they say. Make step {n} only when they ask to go on."
            );
        }

        if self.is_finished() {
            if self.closed {
                return "NOW: This arc is already closed. Do not repeat the closing summary. Briefly ask what they want to tackle next or answer their question. Make nothing."
                    .to_string();
            }
            return "NOW: The arc is finished. In one line, note only what they practised or passed — never claim mastery of anything untested or missed. Make nothing."
                .to_string();
        }

        if let Some(in_progress) = self
            .steps
            .iter()
            .position(|s| s.artifact_id.is_some() && s.done.is_none())
        {
            let n = in_progress + 1;
            return format!(
                "NOW: Step {n} is on the canvas and not finished. Answer what they say. Make nothing new unless they ask."
            );
        }

        if let Some(next_idx) = self.next_unmade() {
            let next = &self.steps[next_idx];
            let n = next_idx + 1;
            if next_idx == 0 {
                return format!(
                    "NOW: Make step 1 ({}, {}): \"{}\".",
                    next.purpose, next.kind, next.title
                );
            }
            let prev_evidence = self.steps[next_idx - 1]
                .done
                .as_deref()
                .unwrap_or("finished");
            if evidence_names_misses(prev_evidence) {
                return format!(
                    "NOW: Step {} is done ({prev_evidence}). Make step {n} ({}, {}): \"{}\", narrowed to what they missed.",
                    next_idx, next.purpose, next.kind, next.title
                );
            }
            return format!(
                "NOW: Step {} is done ({prev_evidence}). Make step {n} ({}, {}): \"{}\".",
                next_idx, next.purpose, next.kind, next.title
            );
        }

        "NOW: The arc is finished. Say in one line what they can do now. Make nothing.".to_string()
    }

    /// If the current made-but-unfinished step has nothing interactive to complete (a cheatsheet,
    /// explainer, finished board, or passive lesson) and the learner says to go on, mark it done
    /// so the arc advances instead of blocking the next step.
    pub fn complete_passive_step_on_go_on(
        &mut self,
        learner_message: &str,
        load_html: impl FnOnce(&str) -> Option<String>,
    ) -> bool {
        if !is_go_on_message(learner_message) {
            return false;
        }
        let Some(idx) = self
            .steps
            .iter()
            .position(|s| s.artifact_id.is_some() && s.done.is_none())
        else {
            return false;
        };
        let kind = self.steps[idx].kind.as_str();
        let html = if kind == "lesson" {
            self.steps[idx]
                .artifact_id
                .as_deref()
                .and_then(load_html)
        } else {
            None
        };
        if !step_has_nothing_to_complete(kind, html.as_deref()) {
            return false;
        }
        self.steps[idx].done = Some("learner moved on".to_string());
        true
    }

    /// Renders the `[LESSON ARC]` block and its `NOW:` line for the Tier-2 context tail (T11).
    pub fn render_tail(&self) -> String {
        let mut out = format!("[LESSON ARC] goal: {}\n", self.goal);
        for (idx, step) in self.steps.iter().enumerate() {
            let n = idx + 1;
            if let Some(ev) = step.done.as_deref() {
                out.push_str(&format!(
                    "{n}. {} {} \"{}\" - done: {ev}\n",
                    step.purpose, step.kind, step.title
                ));
            } else if step.artifact_id.is_some() {
                out.push_str(&format!(
                    "{n}. {} {} \"{}\" - made, not finished\n",
                    step.purpose, step.kind, step.title
                ));
            } else {
                out.push_str(&format!(
                    "{n}. {} {} \"{}\"\n",
                    step.purpose, step.kind, step.title
                ));
            }
        }
        out.push_str(&self.now_line());
        out
    }
}

fn evidence_names_misses(evidence: &str) -> bool {
    let lower = evidence.to_ascii_lowercase();
    lower.contains("miss") || lower.contains("again") || lower.contains("wrong")
}

/// Returns `true` when an artifact step has no interactive completion gate that emits
/// `quiz_submit`, `flashcard_rate`, `step_complete`, or `arc_evidence`.
pub fn step_has_nothing_to_complete(kind: &str, html: Option<&str>) -> bool {
    match kind {
        "cheatsheet" | "explainer" | "board" => true,
        "lesson" => html.is_none_or(|h| {
            let lower = h.to_ascii_lowercase();
            !lower.contains("<didactum-stepper")
                && !lower.contains("<didactum-quiz")
                && !lower.contains("<didactum-test")
                && !lower.contains("<didactum-flashcards")
        }),
        _ => false,
    }
}

/// Returns `true` when a learner message is a concise "go on / next / ok" signal rather than
/// a question or attempt on the current page.
pub fn is_go_on_message(msg: &str) -> bool {
    let normalized = msg
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let trimmed = normalized.trim_matches(|c: char| matches!(c, '.' | '!' | ',' | ';' | '…' | ' '));
    if trimmed.is_empty() || trimmed.len() > 120 {
        return false;
    }
    const EXACT: &[&str] = &[
        "ok",
        "okay",
        "k",
        "yes",
        "yep",
        "yeah",
        "sure",
        "got it",
        "understood",
        "makes sense",
        "done",
        "finished",
        "ready",
        "next",
        "continue",
        "go on",
        "keep going",
        "move on",
        "carry on",
        "proceed",
        "next step",
        "what's next",
        "whats next",
        "what's next?",
        "whats next?",
        "im ready",
        "i'm ready",
        "all set",
        "sounds good",
        "cool",
        "great",
        "thanks",
        "thank you",
        "ok next",
        "ok go on",
        "ok continue",
        "ok ready",
        "si",
        "sí",
        "vale",
        "listo",
        "lista",
        "siguiente",
        "continua",
        "continúa",
        "adelante",
        "entendido",
        "hecho",
        "bien",
        "de acuerdo",
        "d'accord",
        "weiter",
        "fertig",
    ];
    if EXACT.contains(&trimmed) {
        return true;
    }
    if trimmed.contains('?') {
        return false;
    }
    const PHRASES: &[&str] = &[
        "go on",
        "move on",
        "next step",
        "keep going",
        "let's continue",
        "lets continue",
        "ready for the next",
        "ready to move on",
        "siguiente paso",
        "podemos continuar",
        "sigamos",
    ];
    PHRASES.iter().any(|p| trimmed.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_arc_continues_once_per_finished_step() {
        // 1. No plan -> cannot continue.
        let no_plan: Option<Arc> = None;
        assert_eq!(no_plan.as_ref().and_then(Arc::may_continue), None);

        // Build a 3-step arc (cap is steps.len() - 1 = 2 continuations).
        let mut arc = Arc::from_plan(
            &json!({
                "goal": "Understand division by zero",
                "steps": [
                    { "purpose": "explore", "kind": "board", "title": "A proof that 2 = 1" },
                    { "purpose": "explain", "kind": "notebook", "title": "What dividing undoes" },
                    { "purpose": "practise", "kind": "quiz", "title": "Spot the illegal step" }
                ]
            }),
            None,
        )
        .expect("valid 3-step arc");

        // 2. Step 1 not yet made or done -> None.
        assert_eq!(arc.may_continue(), None);
        arc.mark_made(0, "board-1");
        assert_eq!(arc.may_continue(), None);

        // 3. Step 1 finished -> may continue once (returns index 0).
        assert!(arc.mark_done("board-1", "found the lie after 2 misses"));
        assert_eq!(arc.may_continue(), Some(0));
        assert!(arc.render_tail().contains("narrowed to what they missed"));

        // 4. Already fired for step 1 (`auto = true`) -> None.
        arc.steps[0].auto = true;
        arc.continued = 1;
        assert_eq!(arc.may_continue(), None);

        // 5. Step 2 made & done -> may continue, unless paused or cap reached.
        arc.mark_made(1, "nb-2");
        assert_eq!(arc.may_continue(), None);
        assert!(arc.mark_done("nb-2", "worked through all 4 steps"));
        assert_eq!(arc.may_continue(), Some(1));

        // 6. Paused -> None.
        arc.paused = true;
        assert_eq!(arc.may_continue(), None);
        arc.paused = false;

        // 7. Cap reached (`continued == steps.len() - 1`) -> None.
        arc.continued = 2;
        assert_eq!(arc.may_continue(), None);
    }

    #[test]
    fn test_passive_step_completes_when_learner_says_go_on() {
        let mut arc = Arc::from_plan(
            &json!({
                "goal": "Learn periodic table",
                "steps": [
                    { "purpose": "keep", "kind": "cheatsheet", "title": "First 20 elements" },
                    { "purpose": "explore", "kind": "board", "title": "Group patterns" },
                    { "purpose": "explain", "kind": "lesson", "title": "Shell filling" },
                    { "purpose": "practise", "kind": "quiz", "title": "Element recall" }
                ]
            }),
            None,
        )
        .expect("valid arc");

        // Step 1 (cheatsheet): asking a question does NOT mark it done.
        arc.mark_made(0, "cs-1");
        assert!(!arc.complete_passive_step_on_go_on("why is neon noble?", |_| None));
        assert!(arc.steps[0].done.is_none());

        // Saying "ok" marks the cheatsheet step done and advances NOW: to step 2.
        assert!(arc.complete_passive_step_on_go_on("ok", |_| None));
        assert!(arc.steps[0].done.is_some());
        assert!(arc.now_line().contains("Make step 2"));

        // Step 2 (finished board): saying "go on" marks it done.
        arc.mark_made(1, "bd-2");
        assert!(arc.complete_passive_step_on_go_on("go on", |_| None));
        assert!(arc.steps[1].done.is_some());

        // Step 3 (lesson): with a stepper, "ok" does NOT mark it done; without one, "siguiente" DOES.
        arc.mark_made(2, "les-3");
        assert!(!arc.complete_passive_step_on_go_on("ok", |_| {
            Some("<didactum-stepper><section>1</section></didactum-stepper>".into())
        }));
        assert!(arc.steps[2].done.is_none());
        assert!(arc.complete_passive_step_on_go_on("siguiente", |_| {
            Some("<article><p>Passive reading page</p></article>".into())
        }));
        assert!(arc.steps[2].done.is_some());

        // Step 4 (quiz): interactive kind is NEVER marked done by "ok".
        arc.mark_made(3, "qz-4");
        assert!(!arc.complete_passive_step_on_go_on("ok", |_| None));
        assert!(arc.steps[3].done.is_none());
    }

    #[test]
    fn test_finished_arc_closes_once_without_unearned_mastery_or_duplicate_summary() {
        let mut arc = Arc::from_plan(
            &json!({
                "goal": "Prepare for statistics exam",
                "steps": [
                    { "purpose": "check", "kind": "test", "title": "Diagnostic" },
                    { "purpose": "keep", "kind": "flashcards", "title": "Key formulas" }
                ]
            }),
            None,
        )
        .expect("valid arc");

        arc.mark_made(0, "t-1");
        arc.mark_done("t-1", "scored 1/2, missed: hypothesis testing");
        arc.mark_made(1, "fc-2");
        assert!(!arc.mark_closed_if_finished());
        arc.mark_done("fc-2", "rated 8 cards, 1 again");

        let first_close = arc.now_line();
        assert!(first_close.contains("never claim mastery"));
        assert!(!first_close.contains("Say in one line what they can do now"));
        assert!(arc.mark_closed_if_finished());
        assert!(!arc.mark_closed_if_finished());

        let after_close = arc.now_line();
        assert!(after_close.contains("Do not repeat the closing summary"));
    }
}
