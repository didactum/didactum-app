use db::{retrievability, CreateExplainerInput, DidactumDb, DueScope, NewFlashcard, StageCard};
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

/// Outcome guard: with nothing due there is still something to recall.
#[test]
fn practice_covers_lapses_and_missed_concepts_when_nothing_is_due() {
    let db = DidactumDb::open_in_memory().expect("db");
    let optics = lesson(&db, "Optics");
    let tides = lesson(&db, "Tides");
    let card = |front: &str| NewFlashcard { front: front.into(), back: "A".into(), hint: None };
    let cards = db
        .add_flashcards(&optics, vec![card("Solid card"), card("Lapsed card")])
        .expect("cards");
    db.rate_flashcard(&cards[0].id, FlashcardRating::Good).expect("rate");
    db.rate_flashcard(&cards[1].id, FlashcardRating::Again).expect("rate");
    assert!(db.list_due_flashcards(None, None).expect("due").is_empty());

    db.record_misconception(&optics, "Refraction", "Light speeds up", "Light slows down")
        .expect("misconception");
    db.record_quiz_attempt(&tides, 0, 1, vec!["Neap tide".into()]).expect("quiz");
    db.record_quiz_attempt(&tides, 1, 1, vec![]).expect("retake clears the miss");
    db.record_quiz_attempt(&optics, 1, 2, vec!["refraction".into()]).expect("quiz");

    let all = db.list_practice_candidates(DueScope::default(), None).expect("practice");
    let fronts: Vec<(&str, &str, bool)> = all
        .iter()
        .map(|i| (i.card.front.as_str(), i.card.back.as_str(), i.missed))
        .collect();
    assert_eq!(fronts, [("refraction", "Light slows down", true), ("Lapsed card", "A", false)]);

    let scoped = DueScope { explainer: Some(&tides), ..DueScope::default() };
    assert!(db.list_practice_candidates(scoped, None).expect("scoped").is_empty());
}

#[test]
fn practice_picks_fading_cards_and_falls_back_to_the_weakest() {
    let db = DidactumDb::open_in_memory().expect("db");
    let e = lesson(&db, "Optics");
    let card = |front: &str| NewFlashcard { front: front.into(), back: "A".into(), hint: None };
    let cards = db.add_flashcards(&e, vec![card("Fresh"), card("Old")]).expect("cards");
    let mut snapshots = Vec::new();
    for c in &cards {
        snapshots.push(db.rate_flashcard_with_snapshot(&c.id, FlashcardRating::Good).expect("rate").1);
    }
    let fronts = || -> Vec<String> {
        db.list_practice_candidates(DueScope::default(), None)
            .expect("practice")
            .into_iter()
            .map(|i| i.card.front)
            .collect()
    };
    // Nothing fading or lapsed: the whole reviewed deck is still on offer.
    assert_eq!(fronts().len(), 2);

    let mut old = snapshots.remove(1);
    old.repetitions = 1;
    old.interval_days = 1;
    old.last_reviewed_at = Some(old.due_at - 30 * 86_400);
    db.undo_flashcard_rating(&old).expect("age the card");
    assert_eq!(fronts(), ["Old"]);
}
