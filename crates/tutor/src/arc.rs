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
        if step.done.is_none() {
            return None;
        }
        Some(prev)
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

        if !self.steps.is_empty() && self.steps.iter().all(|s| s.done.is_some()) {
            return "NOW: The arc is finished. Say in one line what they can do now. Make nothing."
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
}
