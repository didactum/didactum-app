//! The explainer survives what a model really writes, and every change to a sheet can be taken
//! back and done again exactly.

use stage::{Session, Severity, StageCommand, StageDoc};
use stage::{CommandError, EditMode, FormBlock, Op, StageDelta, StageHost, StageRequest, Stages};

struct Quiet;
impl StageHost for Quiet {
    fn deliver(&mut self, _: &StageDelta) {}
    fn senses(&self) -> stage::Senses {
        stage::Senses::ALL
    }
}

fn film(session: &Session) -> serde_json::Value {
    let film = session.scene().iter().find_map(|(_, op)| match op {
        Op::Embed { json, .. } => Some(json.clone()),
        _ => None,
    });
    film.expect("the explainer drew a film")
}

#[test]
fn a_sloppy_script_still_animates_and_says_what_it_skipped() {
    let mut s = Session::new("sloppy");
    s.feed(concat!(
        "@explainer\n```\n1. Show box “The Sun” \n- show box earth Earth at right;\n",
        "sun => earth \"pulls\"\nfrobnicate the flux\n",
        "together { highlight the-sun\nnarrate \"One thing.\"\nnarrate \"And another, rather longer, thing to read.\"\n",
    ));
    s.finish();
    let told: Vec<String> = s.findings().into_iter().map(|f| f.message).collect();
    assert!(told.iter().any(|m| m.starts_with("Skipped ") && m.contains("frobnicate")), "{told:?}");
    // The arrow reached "The Sun" by its short name, and nothing is too quick or piled up.
    assert!(!told.iter().any(|m| m.contains("Nothing was shown") || m.starts_with("TextHold") || m.starts_with("Crowd")), "{told:?}");
    let parts = film(&s)["parts"].to_string();
    for word in ["The Sun", "Earth", "pulls", "And another"] {
        assert!(parts.contains(word), "{word} is missing from {parts}");
    }
}

fn form(id: &str, form: &str, source: &str) -> FormBlock {
    FormBlock { id: id.into(), form: form.into(), args: String::new(), source: source.into(), bare: false }
}

/// What a sheet is: its forms and what they drew.
fn state(s: &Session) -> (StageDoc, Vec<(String, Op)>) {
    (s.document(), s.scene().to_vec())
}

#[test]
fn undo_and_redo_restore_every_step_exactly() {
    let mut s = Session::new("steps");
    let commands = [
        StageCommand::AddForm { form: form("sum", "math", "x^2 + y^2"), at: None },
        StageCommand::ApplyExplainerScript { id: "why".into(), script: "show 3d-axes ax\nshow 3d-vector v (1,1,1)".into() },
        StageCommand::SetCamera3D { id: "why".into(), camera: Some(stage::explainer::Camera { yaw: 80.0, ..Default::default() }) },
        StageCommand::UpdateForm { id: "sum".into(), args: None, source: "a^2 + b^2".into() },
        StageCommand::ReorderForm { id: "why".into(), to: 0 },
        StageCommand::Batch(vec![
            StageCommand::RemoveForm { id: "sum".into() },
            StageCommand::AddForm { form: form("next", "math", "c^2"), at: Some(0) },
        ]),
    ];
    let mut seen = vec![state(&s)];
    for command in commands {
        s.execute(command).unwrap();
        assert_ne!(&state(&s), seen.last().unwrap(), "each command changes the sheet");
        seen.push(state(&s));
    }
    for want in seen.iter().rev().skip(1) {
        s.undo().unwrap();
        assert_eq!(&state(&s), want);
    }
    assert_eq!(s.undo().unwrap_err(), CommandError::NothingToUndo);
    for want in &seen[1..] {
        s.redo().unwrap();
        assert_eq!(&state(&s), want);
    }
    assert_eq!(s.redo().unwrap_err(), CommandError::NothingToRedo);

    // A new change after an undo drops what could have been redone.
    s.undo().unwrap();
    s.execute(StageCommand::RemoveForm { id: "why".into() }).unwrap();
    assert!(!s.history().can_redo());
}

#[test]
fn a_refused_command_changes_nothing() {
    let mut s = Session::new("refuse");
    s.execute(StageCommand::AddForm { form: form("sum", "math", "x^2"), at: None }).unwrap();
    let before = state(&s);
    let refused = [
        // Lines that would break out of their form.
        StageCommand::UpdateForm { id: "sum".into(), args: None, source: "x\n@explainer other\nshow box a".into() },
        StageCommand::UpdateForm { id: "sum".into(), args: None, source: "x\nput stray \"S\"".into() },
        // The second half fails, so the first half must not stay.
        StageCommand::Batch(vec![StageCommand::RemoveForm { id: "sum".into() }, StageCommand::RemoveForm { id: "gone".into() }]),
        StageCommand::ApplyExplainerScript { id: "sum".into(), script: "show box a".into() },
    ];
    for command in refused {
        assert!(s.execute(command.clone()).is_err(), "{command:?}");
        assert_eq!(state(&s), before);
        assert_eq!(s.history().entries(9).len(), 1);
    }
}

#[test]
fn lines_written_with_express_are_undone_as_drawn() {
    let mut stages = Stages::default();
    let show = |stages: &mut Stages, source: &str, edit: EditMode| {
        let request = StageRequest::StageShow {
            aim: String::new(),
            form: String::new(),
            source: source.into(),
            id: Some("sheet".into()),
            edit: Some(edit),
        };
        assert!(stages.handle(request, &mut Quiet).ok);
    };
    show(&mut stages, "@math\nx^2", EditMode::Replace);
    let first = state(stages.session("sheet").unwrap());
    // An appended bare line goes on the board, not into the block the last call left open, even
    // when it would read as more of that block.
    show(&mut stages, "y^3", EditMode::Append);
    let second = state(stages.session("sheet").unwrap());
    assert_eq!(second.0.forms.len(), 2, "{:?}", second.0);
    show(&mut stages, "@math\ny^2", EditMode::Replace);
    let third = state(stages.session("sheet").unwrap());

    let session = stages.session_mut("sheet").unwrap();
    session.undo().unwrap();
    assert_eq!(state(session), second);
    session.undo().unwrap();
    assert_eq!(state(session), first);
    session.redo().unwrap();
    session.redo().unwrap();
    assert_eq!(state(session), third);
    assert!(!session.findings().iter().any(|f| f.severity == Severity::Error));
}

#[test]
fn history_forgets_the_oldest_past_its_bound() {
    let mut s = Session::new("long");
    s.execute(StageCommand::AddForm { form: form("sum", "math", "0"), at: None }).unwrap();
    for n in 1..=stage::commands::HISTORY_LIMIT + 5 {
        s.execute(StageCommand::UpdateForm { id: "sum".into(), args: None, source: n.to_string() }).unwrap();
    }
    let mut undone = 0;
    while s.undo().is_ok() {
        undone += 1;
    }
    assert_eq!(undone, stage::commands::HISTORY_LIMIT);
    assert_eq!(s.document().get("sum").map(|f| f.source.as_str()), Some("5"));
}
