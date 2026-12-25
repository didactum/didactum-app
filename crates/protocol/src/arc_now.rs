//! Single source of truth for rendering a lesson arc's `[LESSON ARC]` tail and `NOW:` line,
//! shared by the in-app tutor (`tutor`) and the MCP server (`didactum-mcp`).

#[derive(Debug, Clone, Copy)]
pub struct ArcStepView<'a> {
    pub purpose: &'a str,
    pub kind: &'a str,
    pub title: &'a str,
    pub has_artifact: bool,
    pub done: Option<&'a str>,
    /// True when this step has no interactive completion gate (`cheatsheet`, `explainer`,
    /// `board`, or a passive `lesson` without interactive Study Kit elements).
    pub passive: bool,
    /// True once the learner has sent a message after this step was made.
    pub learner_replied: bool,
    /// A background build is writing this step.
    pub building: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ArcNowView<'a> {
    pub goal: &'a str,
    pub steps: &'a [ArcStepView<'a>],
    pub paused: bool,
    pub closed: bool,
}

fn next_unmade_index(steps: &[ArcStepView<'_>]) -> Option<usize> {
    steps.iter().position(|s| !s.has_artifact && s.done.is_none())
}

fn evidence_names_misses(evidence: &str) -> bool {
    let lower = evidence.to_ascii_lowercase();
    lower.contains("miss") || lower.contains("again") || lower.contains("wrong")
}

/// Computes the single imperative `NOW:` line for an arc state.
pub fn compute_arc_now_line(view: &ArcNowView<'_>) -> String {
    if view.paused {
        let n = next_unmade_index(view.steps)
            .map(|i| i + 1)
            .unwrap_or_else(|| view.steps.len().max(1));
        return format!(
            "NOW: They stopped you. Answer what they say. Make step {n} only when they ask to go on."
        );
    }

    if !view.steps.is_empty() && view.steps.iter().all(|s| s.done.is_some()) {
        if view.closed {
            return "NOW: This arc is already closed. Do not repeat the closing summary. Briefly ask what they want to tackle next or answer their question. Make nothing."
                .to_string();
        }
        return "NOW: The arc is finished. In one line, note only what they practised or passed — never claim mastery of anything untested or missed. Make nothing."
            .to_string();
    }

    // An unanswered board with the next step under way: never draw the board again.
    let after_board = view.steps.windows(2).position(|pair| {
        let [board, next] = pair else { return false };
        board.kind == "board"
            && board.has_artifact
            && board.done.is_none()
            && next.done.is_none()
            && (next.building || next.has_artifact)
    });
    if let Some(idx) = after_board {
        let next = idx + 2;
        let state = if view.steps[idx + 1].has_artifact { "ready" } else { "being built" };
        return format!(
            "NOW: Step {} is on the board and step {next} is {state}. Answer what they say. If they want to go on, or the board did not work, send them to step {next}. Do not draw the board again.",
            idx + 1
        );
    }

    if let Some(idx) = next_unmade_index(view.steps).filter(|&i| view.steps[i].building) {
        return format!(
            "NOW: Step {} is being built. Talk about the idea behind it. Make nothing new unless they ask.",
            idx + 1
        );
    }

    if let Some(in_progress) = view
        .steps
        .iter()
        .position(|s| s.has_artifact && s.done.is_none())
    {
        let step = &view.steps[in_progress];
        let n = in_progress + 1;
        if step.passive && step.learner_replied {
            if let Some(next_idx) = next_unmade_index(view.steps) {
                let next = &view.steps[next_idx];
                return format!(
                    "NOW: Step {n} ({}) has no completion gate. Read their message: answer it if they are asking about step {n}, or make step {} ({}, {}): \"{}\" if they are ready to go on.",
                    step.kind,
                    next_idx + 1,
                    next.purpose,
                    next.kind,
                    next.title
                );
            }
            return format!(
                "NOW: Step {n} ({}) has no completion gate and is the last step. Read their message: answer it if they are asking about it, or close the arc in one line noting only what they practised or passed — never claim mastery of anything untested or missed.",
                step.kind
            );
        }
        return format!(
            "NOW: Step {n} is on the canvas and not finished. Answer what they say. Make nothing new unless they ask."
        );
    }

    if let Some(next_idx) = next_unmade_index(view.steps) {
        let next = &view.steps[next_idx];
        let n = next_idx + 1;
        if next_idx == 0 {
            return format!(
                "NOW: Make step 1 ({}, {}): \"{}\".",
                next.purpose, next.kind, next.title
            );
        }
        let prev_evidence = view.steps[next_idx - 1].done.unwrap_or("finished");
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

    "NOW: The arc is finished. In one line, note only what they practised or passed — never claim mastery of anything untested or missed. Make nothing."
        .to_string()
}

/// Renders the `[LESSON ARC]` block and its `NOW:` line from one shared formatter.
pub fn render_arc_tail(view: &ArcNowView<'_>) -> String {
    let mut out = format!("[LESSON ARC] goal: {}\n", view.goal);
    for (idx, step) in view.steps.iter().enumerate() {
        let n = idx + 1;
        if let Some(ev) = step.done {
            out.push_str(&format!(
                "{n}. {} {} \"{}\" - done: {ev}\n",
                step.purpose, step.kind, step.title
            ));
        } else if step.has_artifact {
            out.push_str(&format!(
                "{n}. {} {} \"{}\" - made, not finished\n",
                step.purpose, step.kind, step.title
            ));
        } else {
            let being_built = if step.building { " - being built" } else { "" };
            out.push_str(&format!(
                "{n}. {} {} \"{}\"{being_built}\n",
                step.purpose, step.kind, step.title
            ));
        }
    }
    out.push_str(&compute_arc_now_line(view));
    out
}
