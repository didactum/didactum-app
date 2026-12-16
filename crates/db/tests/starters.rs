use db::{DidactumDb, FLAGSHIP_STARTER_SLUG};

#[test]
fn fresh_database_seeds_three_lessons_cards_and_links_once() {
    let db = DidactumDb::open_in_memory().unwrap();
    let mut pages = 0;
    assert!(db
        .seed_starter_lessons(|_, version, html| {
            assert_eq!(version, 1);
            assert!(html.contains("<didactum-quiz>"));
            pages += 1;
            Ok(())
        })
        .unwrap());
    assert_eq!(pages, 3);
    assert!(!db.seed_starter_lessons(|_, _, _| Ok(())).unwrap());

    let stats = db.get_study_stats().unwrap();
    assert_eq!(stats.total_explainers, 3);
    assert!(stats.total_flashcards >= 12);
    assert!(stats.due_flashcards >= 12);
    assert!(db.list_concept_graph(None).unwrap().edges.len() >= 2);
    db.get_explainer(FLAGSHIP_STARTER_SLUG).unwrap();

    // Emptying the shelf does not bring the starters back at the next launch.
    for slug in [FLAGSHIP_STARTER_SLUG, "slope-and-derivatives", "balancing-chemical-equations"] {
        db.delete_explainer(slug).unwrap();
    }
    assert!(!db.seed_starter_lessons(|_, _, _| Ok(())).unwrap());
    assert_eq!(db.get_study_stats().unwrap().total_explainers, 0);
}

#[test]
fn existing_library_is_left_alone() {
    let db = DidactumDb::open_in_memory().unwrap();
    db.create_explainer(db::CreateExplainerInput { title: "Mine".into(), ..Default::default() }).unwrap();
    assert!(!db.seed_starter_lessons(|_, _, _| Ok(())).unwrap());
    assert_eq!(db.get_study_stats().unwrap().total_explainers, 1);
}
