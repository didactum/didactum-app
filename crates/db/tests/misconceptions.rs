use db::{retrievability, CreateExplainerInput, ExamAnswer, DidactumDb, DueScope, NewFlashcard, StageCard};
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
    let cleared = db
        .resolve_misconceptions_for(&e, &["motion".into(), "nonexistent".into()])
        .expect("resolve by concept");
    assert_eq!(cleared, 1);
    assert!(db.list_open_misconceptions(Some(&e)).expect("list").is_empty());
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

/// Critical path: an exam mixes lessons, never says which option is right, and is graded and logged.
#[test]
fn forge_subject_exam_interleaves_grades_and_logs_without_spoilers() {
    let db = DidactumDb::open_in_memory().expect("db");
    let (waves, optics) = (lesson(&db, "Waves"), lesson(&db, "Optics"));
    let quiz = |name: &str| {
        let items: Vec<String> = (1..=3)
            .map(|n| format!(r#"{{"q":"{name} {n}?","options":["right {name} {n}","wrong {name} {n}"],"answer":0,"concept":"{name}{n}"}}"#))
            .collect();
        format!(r#"<p>x</p><didactum-quiz data-title="t"><script type="application/json">[{}]</script></didactum-quiz>"#, items.join(","))
    };
    let (waves_html, optics_html) = (quiz("w"), quiz("o"));
    let read = |id: &str, _| Some(if id == waves { waves_html.clone() } else { optics_html.clone() });
    db.record_misconception(&optics, "Lens", "Lenses add light", "Lenses bend light").expect("trap");

    let all = DueScope::default();
    let exam = db.forge_subject_exam(all, 50, 7, read).expect("forge");
    assert_eq!(exam, db.forge_subject_exam(all, 50, 7, read).expect("same seed"));
    assert_eq!(exam.len(), 7);
    assert!(exam.windows(2).all(|w| w[0].explainer_id != w[1].explainer_id), "interleaved");
    assert!(!serde_json::to_string(&exam).expect("json").contains("answer"));

    // Every waves question right; every optics pick wrong.
    let answers: Vec<ExamAnswer> = exam
        .iter()
        .map(|q| {
            let want = if q.explainer_id == waves { "right" } else if q.prompt.is_empty() { "Lenses add" } else { "wrong" };
            let choice = q.options.iter().find(|o| o.starts_with(want)).expect("option").clone();
            ExamAnswer { id: q.id.clone(), choice }
        })
        .collect();
    let (result, attempts) = db.submit_subject_exam(all, &answers, read).expect("grade");
    assert_eq!((result.correct, result.total), (3, 7));
    let topics: Vec<_> = result.topics.iter().map(|t| (t.name.as_str(), t.correct, t.total)).collect();
    assert_eq!(topics, [("Optics", 0, 4), ("Waves", 3, 3)]);
    assert!(!serde_json::to_string(&result).expect("json").contains("right o"), "no spoilers");
    assert_eq!(attempts.len(), 2);
    assert_eq!(db.get_study_stats().expect("stats").total_quizzes_taken, 2);
    let open = db.list_open_misconceptions(Some(&optics)).expect("open");
    assert_eq!(open.len(), 4);
    assert_eq!(open.iter().find(|m| m.concept == "Lens").map(|m| m.hits), Some(2));

    // The misses come back once each, and answering them right clears them.
    let again = db.forge_subject_exam(all, 50, 8, read).expect("again");
    assert_eq!(again.len(), 7);
    let fixed: Vec<ExamAnswer> = again
        .iter()
        .filter(|q| q.explainer_id == optics)
        .map(|q| {
            let choice = q.options.iter().find(|o| o.starts_with("right") || *o == "Lenses bend light").expect("option");
            ExamAnswer { id: q.id.clone(), choice: choice.clone() }
        })
        .collect();
    db.submit_subject_exam(all, &fixed, read).expect("grade again");
    assert!(db.list_open_misconceptions(None).expect("open").is_empty());
}

/// Critical path: a lesson with cards but no quiz widgets still yields a gradable exam, and the
/// paper never shows which option is the card's back.
#[test]
fn flashcards_stand_in_for_missing_quiz_questions() {
    let db = DidactumDb::open_in_memory().expect("db");
    let e = lesson(&db, "Tides");
    let card = |f: &str, b: &str| NewFlashcard { front: f.into(), back: b.into(), hint: None };
    db.add_flashcards(&e, vec![card("Cause of tides?", "The Moon"), card("Spring tide?", "Sun and Moon align"), card("Neap tide?", "Sun and Moon at right angles")])
        .expect("cards");
    let all = DueScope::default();
    let read = |_: &str, _| None;
    let exam = db.forge_subject_exam(all, 10, 3, read).expect("forge");
    assert_eq!(exam.len(), 3);
    assert!(exam.iter().all(|q| q.id.starts_with("card:") && q.options.len() == 3));
    assert_eq!(exam, db.forge_subject_exam(all, 10, 3, read).expect("same seed"));
    assert!(!serde_json::to_string(&exam).expect("json").contains("answer"));

    let answers: Vec<ExamAnswer> = exam
        .iter()
        .map(|q| ExamAnswer { id: q.id.clone(), choice: if q.prompt.starts_with("Cause") { "The Moon".into() } else { "x".into() } })
        .collect();
    let (result, _) = db.submit_subject_exam(all, &answers, read).expect("grade");
    assert_eq!((result.correct, result.total), (1, 3));
    assert!(!serde_json::to_string(&result).expect("json").contains("right angles"), "no spoilers");
}

/// Critical path & scar: exam_bank scopes flashcards in SQLite and persists extracted quiz items
/// by (explainer_id, version) across forge -> submit -> re-forge, invalidating on version bump.
#[test]
fn exam_bank_persists_quiz_index_by_version_and_scopes_flashcards() {
    let db = DidactumDb::open_in_memory().expect("db");
    let physics = db
        .create_explainer(CreateExplainerInput {
            title: "Kinematics".into(),
            subject: Some("Physics".into()),
            html_body: "<p>v1</p>".into(),
            ..Default::default()
        })
        .expect("physics")
        .summary
        .id;
    let history = db
        .create_explainer(CreateExplainerInput {
            title: "Rome".into(),
            subject: Some("History".into()),
            html_body: "<p>v1</p>".into(),
            ..Default::default()
        })
        .expect("history")
        .summary
        .id;
    db.add_flashcards(
        &history,
        vec![
            NewFlashcard { front: "Capital of Rome?".into(), back: "Rome".into(), hint: None },
            NewFlashcard { front: "River in Rome?".into(), back: "Tiber".into(), hint: None },
        ],
    )
    .expect("history cards");

    let quiz_v1 = r#"<didactum-quiz><script type="application/json">[{"q":"Unit of speed?","options":["m/s","kg"],"answer":0,"concept":"Speed"}]</script></didactum-quiz>"#;
    let quiz_v2 = r#"<didactum-quiz><script type="application/json">[{"q":"Unit of acceleration?","options":["m/s^2","N"],"answer":0,"concept":"Acceleration"}]</script></didactum-quiz>"#;

    let mut reads = 0usize;
    let physics_scope = DueScope { subject: Some("Physics"), ..DueScope::default() };

    let exam = db
        .forge_subject_exam(physics_scope, 10, 1, |id, version| {
            reads += 1;
            assert_eq!((id, version), (physics.as_str(), 1));
            Some(quiz_v1.to_string())
        })
        .expect("forge v1");
    assert_eq!(reads, 1, "first forge indexes the in-scope lesson once");
    assert_eq!(exam.len(), 1);
    assert_eq!(exam[0].prompt, "Unit of speed?");

    let answer = ExamAnswer { id: exam[0].id.clone(), choice: "m/s".into() };
    let (graded, _) = db
        .submit_subject_exam(physics_scope, &[answer], |_, _| {
            reads += 1;
            Some(quiz_v1.to_string())
        })
        .expect("submit v1");
    assert_eq!((graded.correct, graded.total), (1, 1));
    assert_eq!(reads, 1, "submit must hit the persisted quiz index without re-reading HTML");

    let again = db
        .forge_subject_exam(physics_scope, 10, 2, |_, _| {
            reads += 1;
            Some(quiz_v1.to_string())
        })
        .expect("re-forge v1");
    assert_eq!(again.len(), 1);
    assert_eq!(reads, 1, "subsequent forge must hit the persisted quiz index");

    db.record_explainer_version(&physics, "<p>v2</p>", "v2", None, None)
        .expect("bump version");
    let exam_v2 = db
        .forge_subject_exam(physics_scope, 10, 3, |id, version| {
            reads += 1;
            assert_eq!((id, version), (physics.as_str(), 2));
            Some(quiz_v2.to_string())
        })
        .expect("forge v2");
    assert_eq!(reads, 2, "version bump must invalidate and re-index once");
    assert_eq!(exam_v2[0].prompt, "Unit of acceleration?");

    let history_scope = DueScope { subject: Some("History"), ..DueScope::default() };
    let history_exam = db
        .forge_subject_exam(history_scope, 10, 4, |id, _| {
            assert_eq!(id, history);
            None
        })
        .expect("forge history");
    assert_eq!(history_exam.len(), 2);
}
