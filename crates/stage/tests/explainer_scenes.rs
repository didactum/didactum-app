//! What an explainer script becomes: nothing shows before its beat, every verb compiles to legal
//! motion, and the slips a model makes are read as they were meant.

use render::motion::{eval_frame, Scene};
use stage::explainer::{lower, parse, Script, MAX_BEATS};
use stage::{Session, Severity, StageCommand, StageDoc};

fn script(source: &str) -> Script {
    parse(source.lines().enumerate().map(|(i, l)| (i as u32 + 1, l)))
}

/// The scene a script becomes, with everything the motion compiler objects to.
fn scene(source: &str) -> (Scene, Vec<String>) {
    let (spec, _) = lower(&script(source)).expect("something to show");
    let (scene, issues) = Scene::compile(&spec);
    (scene, issues.into_iter().map(|i| i.message).collect())
}

/// The elements showing at `secs`, by id.
fn showing(scene: &Scene, secs: f64) -> Vec<String> {
    let frame = eval_frame(scene, secs);
    frame.elements.iter().filter(|e| e.visibility() > 0.01).map(|e| e.element.id.clone()).collect()
}

#[test]
fn nothing_shows_before_its_beat_and_hidden_words_stay_hidden() {
    let everything = "title \"T\"\nshow box a \"A\"\nshow box m \"M\"\nshow box b \"B\"\nshow 3d-axes ax\n\
                      connect a -> b \"why\"\nnarrate \"Said.\"";
    let (whole, _) = scene(everything);
    assert_eq!(showing(&whole, 0.0), Vec::<String>::new());
    assert_eq!(showing(&whole, whole.secs).len(), whole.elements.len(), "all of it arrives");

    // New words for something already hidden are never shown.
    let (gone, _) = scene("show box a \"Old\"\nhide a\nmorph a \"New\"");
    for step in 0..=100 {
        let ids = showing(&gone, gone.secs * f64::from(step) / 100.0);
        assert!(!ids.iter().any(|id| id.starts_with("n0.w1")), "{ids:?}");
    }
    assert_eq!(showing(&gone, gone.secs), Vec::<String>::new());
}

#[test]
fn nothing_is_added_that_no_beat_would_show() {
    let full = "pause 1\n".repeat(MAX_BEATS);
    for extra in ["show box late \"Late\"\nshow box later\nconnect late -> later", "together {\nshow box late\n}"] {
        let read = script(&format!("{full}{extra}"));
        assert!(read.nodes.is_empty() && read.links.is_empty(), "{:?} {:?}", read.nodes, read.links);
        assert!(read.diagnostics.iter().any(|d| d.message.starts_with("Over ")));
    }
    // One beat left: the first thing takes it, and neither the second nor the arrow gets in.
    let read = script(&format!("{}connect x -> y", "pause 1\n".repeat(MAX_BEATS - 1)));
    assert_eq!((read.nodes.len(), read.links.len()), (1, 0));
}

#[test]
fn a_thing_can_morph_into_a_stroke() {
    for target in ["show arrow t \"to\"", "show 3d-axes t", "show 3d-vector t (1,1,1) \"v\""] {
        let (_, issues) = scene(&format!("show box a \"A\"\n{target}\nmorph a -> t\nhighlight t"));
        assert!(issues.is_empty(), "{target}: {issues:?}");
    }
}

#[test]
fn a_blank_first_line_survives_every_edit() {
    let written = "@explainer why\n\nshow box a \"A\"\n";
    assert_eq!(StageDoc::from_source(written).to_source(), written);

    let mut s = Session::new("blank");
    let apply = |script: &str| StageCommand::ApplyExplainerScript { id: "why".into(), script: script.into() };
    s.execute(apply("@explainer\n\nshow box a \"A\"")).unwrap();
    // A view line above a blank line comes off, and is set again.
    s.execute(apply("camera yaw 10\n\nshow box a \"A\"")).unwrap();
    s.execute(StageCommand::SetCamera3D { id: "why".into(), camera: None }).unwrap();
    assert_eq!(s.document().get("why").map(|f| f.source.as_str()), Some("show box a \"A\""));
    s.execute(StageCommand::SetCamera3D { id: "why".into(), camera: Some(Default::default()) }).unwrap();
    s.undo().unwrap();
    s.execute(StageCommand::UpdateForm { id: "why".into(), args: None, source: "\n\nshow box b".into() }).unwrap();
    assert_eq!(s.document().get("why").map(|f| f.source.as_str()), Some("\n\nshow box b"));
    assert!(!s.findings().iter().any(|f| f.severity == Severity::Error));
}

#[test]
fn an_inner_together_does_not_close_the_outer_one() {
    let read = script("together {\nshow box a\ntogether {\nshow box b\n}\nshow box c\n}\nshow box d");
    assert_eq!(read.beats.iter().map(Vec::len).collect::<Vec<_>>(), [3, 1]);
}

#[test]
fn trailing_comments_title_and_link_read_as_written() {
    let source = "title \"Part # 1\" # heading\nshow box a \"Item #3\" # a note\nshow box b\nlink a -> b \"why\" # x";
    let read = script(source);
    assert_eq!(read.title.as_deref(), Some("Part # 1"));
    assert_eq!(read.nodes[0].label, "Item #3");
    assert_eq!(read.links.len(), 1);
    assert!(read.diagnostics.is_empty(), "{:?}", read.diagnostics);

    // `link` is also a board word; inside an explainer it stays there.
    let mut s = Session::new("link");
    s.feed("@explainer\nshow box a\nshow box b\nlink a -> b\n");
    s.finish();
    assert_eq!(s.document().forms.len(), 1, "{:?}", s.document());
}
