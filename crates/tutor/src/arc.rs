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
    /// True when the made artifact has no interactive completion gate (`cheatsheet`, `explainer`,
    /// an ungated `board`, or a `lesson` with no interactive Study Kit elements).
    #[serde(default)]
    pub passive: bool,
    /// True once the learner has sent a message after this step was made.
    #[serde(default)]
    pub learner_replied: bool,
    /// The background build writing this step, until it lands or gives up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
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
                passive: false,
                learner_replied: false,
                build_id: None,
            });
        }

        let mut steps = Vec::new();
        let continued = if let Some(prev) = previous {
            for s in &prev.steps {
                if s.artifact_id.is_some() || s.done.is_some() || s.build_id.is_some() {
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
        if let Some(s) = self.steps.get(step) {
            let passive = step_has_nothing_to_complete(&s.kind, None);
            self.mark_made_with_passive(step, artifact_id, passive);
        }
    }

    /// Record that `step` (0-based index) has been built with `artifact_id` and whether it has
    /// no interactive completion gate (`passive`).
    pub fn mark_made_with_passive(
        &mut self,
        step: usize,
        artifact_id: impl Into<String>,
        passive: bool,
    ) {
        if let Some(s) = self.steps.get_mut(step) {
            s.artifact_id = Some(artifact_id.into());
            s.build_id = None;
            s.passive = passive;
            s.learner_replied = false;
        }
    }

    /// Record that the learner sent a message while a step is made and unfinished.
    /// The tutor reads the message; the server only records that one arrived.
    /// When that step is the final step of the arc and has no interactive completion gate,
    /// the arc finishes on this message so the closing turn closes it once and later turns
    /// do not offer to close it again (Ruling 38f).
    pub fn note_learner_message(&mut self) -> bool {
        let Some(idx) = self
            .steps
            .iter()
            .position(|s| s.artifact_id.is_some() && s.done.is_none())
        else {
            return false;
        };
        let is_last_step = idx + 1 == self.steps.len()
            && self.steps[..idx].iter().all(|s| s.done.is_some());
        let step = &mut self.steps[idx];
        let mut changed = false;
        if !step.learner_replied {
            step.learner_replied = true;
            changed = true;
        }
        let is_passive = step.passive || matches!(step.kind.as_str(), "cheatsheet" | "explainer");
        if is_last_step && is_passive && step.done.is_none() {
            step.done = Some("learner moved on".to_string());
            changed = true;
        }
        changed
    }

    /// Returns `true` when step `idx` is a made-but-unfinished passive step and the learner has
    /// sent a message since it was made, so the tutor may advance past it by making the next step.
    pub fn can_advance_past_passive(&self, idx: usize, html: Option<&str>) -> bool {
        let Some(step) = self.steps.get(idx) else {
            return false;
        };
        if step.artifact_id.is_none() || step.done.is_some() || !step.learner_replied {
            return false;
        }
        // A board never traps the lesson: once they have answered in chat, it may be left behind.
        if step.kind == "board" {
            true
        } else if html.is_some() {
            step_has_nothing_to_complete(&step.kind, html)
        } else {
            step.passive || step_has_nothing_to_complete(&step.kind, None)
        }
    }

    /// Marks passive step `idx` as done when the tutor makes the following step.
    pub fn complete_passive_step(&mut self, idx: usize) {
        if let Some(step) = self.steps.get_mut(idx) {
            if step.done.is_none() {
                step.done = Some("learner moved on".to_string());
            }
        }
    }

    /// Record learner completion evidence for the step whose `artifact_id` matches. A board before
    /// it, unanswered or never drawn, is left behind, or the arc could never finish.
    /// Returns `true` if a step matched.
    pub fn mark_done(&mut self, artifact_id: &str, evidence: impl Into<String>) -> bool {
        let evidence = evidence.into();
        let Some(idx) = self.steps.iter().rposition(|s| s.artifact_id.as_deref() == Some(artifact_id)) else {
            return false;
        };
        self.steps[idx].done = Some(evidence);
        for board in self.steps[..idx].iter_mut().filter(|s| s.kind == "board") {
            board.done.get_or_insert_with(|| "learner moved on".to_string());
        }
        true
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

    /// Whether a step of the plan was made as `artifact_id`.
    pub fn has_artifact(&self, artifact_id: &str) -> bool {
        self.steps.iter().any(|s| s.artifact_id.as_deref() == Some(artifact_id))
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
        if self.steps[next].build_id.is_some() {
            return None;
        }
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

    fn as_now_views(&self, external_agent: bool) -> Vec<protocol::arc_now::ArcStepView<'_>> {
        self.steps
            .iter()
            .map(|s| protocol::arc_now::ArcStepView {
                purpose: &s.purpose,
                kind: &s.kind,
                title: &s.title,
                has_artifact: s.artifact_id.is_some(),
                done: s.done.as_deref(),
                passive: s.passive || matches!(s.kind.as_str(), "cheatsheet" | "explainer"),
                learner_replied: external_agent || s.learner_replied,
                building: s.build_id.is_some() && s.artifact_id.is_none(),
            })
            .collect()
    }

    /// Computes the single imperative `NOW:` line for this arc state via the shared formatter.
    pub fn now_line(&self) -> String {
        let steps = self.as_now_views(false);
        protocol::arc_now::compute_arc_now_line(&protocol::arc_now::ArcNowView {
            goal: &self.goal,
            steps: &steps,
            paused: self.paused,
            closed: self.closed,
        })
    }

    /// Renders the `[LESSON ARC]` block and its `NOW:` line via the shared formatter.
    pub fn render_tail(&self) -> String {
        let steps = self.as_now_views(false);
        protocol::arc_now::render_arc_tail(&protocol::arc_now::ArcNowView {
            goal: &self.goal,
            steps: &steps,
            paused: self.paused,
            closed: self.closed,
        })
    }

    /// Renders the `[LESSON ARC]` tail for an outside MCP agent, where the learner speaks in the
    /// agent's own chat rather than Didactum's composer so passive steps include the passive-step
    /// `NOW:` guidance (Ruling 37f).
    pub fn render_tail_for_external(&self) -> String {
        let steps = self.as_now_views(true);
        protocol::arc_now::render_arc_tail(&protocol::arc_now::ArcNowView {
            goal: &self.goal,
            steps: &steps,
            paused: self.paused,
            closed: self.closed,
        })
    }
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
    fn test_passive_step_advances_only_after_learner_message_with_no_word_list() {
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

        // Step 1 (cheatsheet): before any learner message, cannot advance past it.
        arc.mark_made(0, "cs-1");
        assert!(!arc.can_advance_past_passive(0, None));
        assert!(arc.now_line().contains("on the canvas and not finished"));

        // After ANY learner message (server does not inspect words or language),
        // the tutor is allowed to read it and advance by making step 2.
        assert!(arc.note_learner_message());
        assert!(arc.can_advance_past_passive(0, None));
        assert!(arc.now_line().contains("has no completion gate"));
        assert!(arc.now_line().contains("make step 2"));
        arc.complete_passive_step(0);
        assert!(arc.steps[0].done.is_some());

        // Step 2 (board): passive once a learner message arrives.
        arc.mark_made(1, "bd-2");
        assert!(!arc.can_advance_past_passive(1, None));
        assert!(arc.note_learner_message());
        assert!(arc.can_advance_past_passive(1, None));
        arc.complete_passive_step(1);

        // Step 3 (lesson): interactive lesson (stepper) cannot advance passively; passive reading lesson can.
        arc.mark_made_with_passive(2, "les-3", false);
        assert!(arc.note_learner_message());
        assert!(!arc.can_advance_past_passive(
            2,
            Some("<didactum-stepper><section>1</section></didactum-stepper>")
        ));
        assert!(arc.can_advance_past_passive(
            2,
            Some("<article><p>Passive reading page</p></article>")
        ));
        arc.complete_passive_step(2);

        // Step 4 (quiz): interactive kind NEVER advances passively even after a learner message.
        arc.mark_made(3, "qz-4");
        assert!(arc.note_learner_message());
        assert!(!arc.can_advance_past_passive(3, None));
    }

    #[test]
    fn finishing_a_later_step_closes_the_boards_skipped_before_it() {
        let plan = json!({ "goal": "Sunspots", "steps": [
            { "purpose": "explore", "kind": "board", "title": "Never drawn" },
            { "purpose": "explore", "kind": "board", "title": "Drawn, unanswered" },
            { "purpose": "explain", "kind": "lesson", "title": "Why brighter" },
            { "purpose": "check", "kind": "board", "title": "Still to draw" }
        ] });
        let mut arc = Arc::from_plan(&plan, None).expect("valid arc");
        arc.mark_made(1, "b2");
        arc.mark_made(2, "les");
        assert!(arc.mark_done("les", "worked through it"));
        assert!(arc.steps[0].done.is_some() && arc.steps[1].done.is_some());
        assert_eq!(arc.steps[3].done, None, "a later board is still to come");
        assert_eq!(arc.next_unmade(), Some(3));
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

        assert!(arc.is_finished());
        let before_close = arc.now_line();
        assert!(arc.mark_closed_if_finished());
        assert!(!arc.mark_closed_if_finished());
        assert_ne!(arc.now_line(), before_close);
    }

    #[test]
    fn test_last_passive_step_finishes_on_next_message_and_closes_once() {
        let mut arc = Arc::from_plan(
            &json!({
                "goal": "Remember key derivatives",
                "steps": [
                    { "purpose": "practise", "kind": "quiz", "title": "Derivative drill" },
                    { "purpose": "keep", "kind": "cheatsheet", "title": "Derivative rules" }
                ]
            }),
            None,
        )
        .expect("valid arc");

        arc.mark_made(0, "q-1");
        arc.mark_done("q-1", "scored 4/4");
        arc.mark_made(1, "cs-2");
        assert!(!arc.is_finished(), "last passive step is not finished before learner's next message");
        assert!(!arc.mark_closed_if_finished());

        // On the learner's next message, the passive final step finishes so the closing turn runs once.
        assert!(arc.note_learner_message());
        assert!(arc.is_finished(), "arc must finish on learner's next message when last step is passive");
        let before_close = arc.now_line();
        assert!(arc.mark_closed_if_finished(), "closing turn marks the finished arc closed");
        let after_close = arc.now_line();
        assert_ne!(after_close, before_close);

        // A follow-up message must not offer to close the arc again.
        assert!(!arc.note_learner_message());
        assert!(!arc.mark_closed_if_finished());
        assert_eq!(arc.now_line(), after_close);

        // An interactive final step (quiz) must NOT finish merely on a learner message.
        let mut interactive_arc = Arc::from_plan(
            &json!({
                "goal": "Check calculus",
                "steps": [
                    { "purpose": "explain", "kind": "cheatsheet", "title": "Summary" },
                    { "purpose": "practise", "kind": "quiz", "title": "Final quiz" }
                ]
            }),
            None,
        )
        .expect("valid arc");
        interactive_arc.mark_made(0, "cs-1");
        interactive_arc.complete_passive_step(0);
        interactive_arc.mark_made(1, "q-2");
        assert!(interactive_arc.note_learner_message());
        assert!(!interactive_arc.is_finished(), "interactive final step must not finish on a chat message alone");
    }
}
