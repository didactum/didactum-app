use db::{DidactumDb, FLAGSHIP_STARTER_SLUG, STARTER_REVISION_KEY};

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

#[test]
fn earlier_starter_pages_are_upgraded_unless_the_learner_edited_them() {
    let db = DidactumDb::open_in_memory().unwrap();
    db.seed_starter_lessons(|_, _, _| Ok(())).unwrap();
    // A library seeded by an earlier release has no revision recorded.
    db.set_setting(STARTER_REVISION_KEY, &serde_json::json!(null)).unwrap();
    db.record_explainer_version("slope-and-derivatives", "<p>mine</p>", "My edit", None, None).unwrap();

    // A page that cannot be stored records no version and is tried again.
    assert!(db.seed_starter_lessons(|_, _, _| Err("disk full".into())).is_err());
    assert_eq!(db.get_explainer(FLAGSHIP_STARTER_SLUG).unwrap().summary.current_version, 1);

    let mut stored = Vec::new();
    db.seed_starter_lessons(|_, version, html| {
        assert_eq!(version, 2);
        stored.push(html.contains("<didactum-lab"));
        Ok(())
    })
    .unwrap();
    assert_eq!(stored, [true, true], "waves and chemistry only");
    assert_eq!(db.get_explainer(FLAGSHIP_STARTER_SLUG).unwrap().summary.current_version, 2);
    assert_eq!(db.get_explainer("slope-and-derivatives").unwrap().summary.current_version, 2);

    db.seed_starter_lessons(|_, _, _| panic!("already current")).unwrap();
}
