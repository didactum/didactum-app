use db::{retrievability, CreateExplainerInput, DidactumDb, NewFlashcard, StageCard};
use protocol::types::{FlashcardRating, LinkRelation};

fn lesson(db: &DidactumDb, title: &str) -> String {
    db.create_explainer(CreateExplainerInput {
        title: title.to_string(),
        html_body: "<p>x</p>".to_string(),
        ..Default::default()
    })
    .expect("create")
    .summary
    .id
}

#[test]
fn retrievability_decays_from_ninety_percent_at_the_interval() {
    let day = 86_400;
    assert_eq!(retrievability(5, None, 100 * day), 0.0);
    assert!((retrievability(5, Some(0), 5 * day) - 0.9).abs() < 1e-9);
    assert!(retrievability(5, Some(0), 50 * day) < retrievability(5, Some(0), 10 * day));
    assert_eq!(retrievability(5, Some(10 * day), 0), 1.0);
}

#[test]
fn stage_sync_updates_in_place_and_keeps_the_schedule() {
    let db = DidactumDb::open_in_memory().expect("db");
    let e = lesson(&db, "Optics");
    let uuid = "7d1c1d3e-4c0e-4f6a-9d0a-3d6c1f0a1b11".to_string();
    let first = db
        .sync_stage_flashcards(&e, vec![StageCard { uuid: uuid.clone(), front: "Q".into(), back: "A".into(), hint: None }])
        .expect("sync");
    db.rate_flashcard(&first[0].id, FlashcardRating::Good).expect("rate");
    let again = db
        .sync_stage_flashcards(&e, vec![StageCard { uuid, front: "Q2".into(), back: "A2".into(), hint: None }])
        .expect("resync");
    assert_eq!(again[0].id, first[0].id);
    assert_eq!(again[0].front, "Q2");
    assert_eq!(again[0].repetitions, 1);
    assert!(db
        .sync_stage_flashcards(&e, vec![StageCard { uuid: "nope".into(), front: "Q".into(), back: "A".into(), hint: None }])
        .is_err());
}

#[test]
fn backtracking_finds_the_weakest_prerequisite_and_survives_cycles() {
    let db = DidactumDb::open_in_memory().expect("db");
    let (top, mid, base) = (lesson(&db, "Top"), lesson(&db, "Mid"), lesson(&db, "Base"));
    db.link_explainers(&top, &mid, LinkRelation::Prerequisite).expect("link");
    db.link_explainers(&mid, &base, LinkRelation::Prerequisite).expect("link");
    // Mid is fresh, Base was never reviewed: the gap is two links down.
    let cards = |e: &str| db.add_flashcards(e, vec![NewFlashcard { front: "q".into(), back: "a".into(), hint: None }]).expect("cards");
    db.rate_flashcard(&cards(&mid)[0].id, FlashcardRating::Easy).expect("rate");
    cards(&base);
    let weak = db.weakest_prerequisite(&top).expect("walk").expect("a gap");
    assert_eq!((weak.explainer_id, weak.depth), (base.clone(), 2));
    assert!(db.weakest_prerequisite(&base).expect("walk").is_none());
}

#[test]
fn retrievability_map_covers_only_explainers_with_cards() {
    let db = DidactumDb::open_in_memory().expect("db");
    let (with, without) = (lesson(&db, "With"), lesson(&db, "Without"));
    let cards = db
        .add_flashcards(&with, vec![NewFlashcard { front: "q".into(), back: "a".into(), hint: None }])
        .expect("cards");
    db.rate_flashcard(&cards[0].id, FlashcardRating::Easy).expect("rate");
    let map = db.retrievability_by_explainer().expect("map");
    assert!(map[&with] > 0.9);
    assert!(!map.contains_key(&without));
}

#[test]
fn trap_exam_is_deterministic_and_marks_the_correction() {
    let db = DidactumDb::open_in_memory().expect("db");
    let e = lesson(&db, "Mechanics");
    db.record_misconception(&e, "Force", "Heavier falls faster", "All fall equally in vacuum").expect("m1");
    db.record_misconception(&e, "Force", "Heavier falls faster", "All fall equally in vacuum").expect("again");
    db.record_misconception(&e, "Motion", "Motion needs force", "Constant velocity needs none").expect("m2");
    let open = db.list_open_misconceptions(Some(&e)).expect("list");
    assert_eq!(open[0].hits, 2);
    let a = db.forge_trap_exam(Some(&e), 5, 7).expect("exam");
    assert_eq!(a, db.forge_trap_exam(Some(&e), 5, 7).expect("exam"));
    assert_eq!(a.len(), 2);
    for q in &a {
        let m = open.iter().find(|m| m.id == q.misconception_id).unwrap();
        assert_eq!(q.options[q.correct_index].text, m.correction);
        assert!(q.options.iter().any(|o| o.is_trap && o.text == m.wrong_belief));
    }
    db.resolve_misconception(&open[0].id).expect("resolve");
    assert_eq!(db.list_open_misconceptions(Some(&e)).expect("list").len(), 1);
}
