use db::{DidactumDb, FLAGSHIP_STARTER_SLUG, STARTER_REVISION_KEY};

#[test]
fn fresh_database_seeds_six_lessons_cards_and_links_once() {
    let db = DidactumDb::open_in_memory().unwrap();
    let mut pages = Vec::new();
    assert!(db
        .seed_starter_lessons(|_, version, html| {
            assert_eq!(version, 1);
            assert!(html.contains("<didactum-quiz>"));
            pages.push(html.to_string());
            Ok(())
        })
        .unwrap());
    assert_eq!(pages.len(), 6);
    assert!(pages.iter().any(|html| html.contains("dk-game")));
    assert!(pages.iter().any(|html| html.contains("<didactum-deck")));
    assert!(pages.iter().any(|html| html.contains("<didactum-perspectives>")));
    assert!(!db.seed_starter_lessons(|_, _, _| Ok(())).unwrap());

    let stats = db.get_study_stats().unwrap();
    assert_eq!(stats.total_explainers, 6);
    assert!(stats.total_flashcards >= 24);
    assert!(stats.due_flashcards >= 24);
    assert!(db.list_concept_graph(None).unwrap().edges.len() >= 5);
    assert_eq!(db.get_setting(STARTER_REVISION_KEY).unwrap(), Some(serde_json::json!(3)));
    for slug in [
        FLAGSHIP_STARTER_SLUG,
        "slope-and-derivatives",
        "balancing-chemical-equations",
        "binary-and-logic-arcade",
        "printing-press-revolution",
        "rhetoric-and-argument",
    ] {
        db.get_explainer(slug).unwrap();
    }

    // Emptying the shelf does not bring the starters back at the next launch.
    for slug in [
        FLAGSHIP_STARTER_SLUG,
        "slope-and-derivatives",
        "balancing-chemical-equations",
        "binary-and-logic-arcade",
        "printing-press-revolution",
        "rhetoric-and-argument",
    ] {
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
    db.seed_starter_lessons(|id, version, html| {
        assert_eq!(version, 2);
        stored.push((id.to_string(), html.contains("<didactum-lab"), html.contains("dk-game"), html.contains("<didactum-deck")));
        Ok(())
    })
    .unwrap();
    assert_eq!(stored.len(), 5, "all five untouched starters are upgraded");
    assert_eq!(stored.iter().filter(|(_, lab, _, _)| *lab).count(), 2, "waves and chemistry labs");
    assert_eq!(stored.iter().filter(|(_, _, game, _)| *game).count(), 1, "binary arcade game");
    assert_eq!(stored.iter().filter(|(_, _, _, deck)| *deck).count(), 1, "printing press deck");
    assert_eq!(db.get_explainer(FLAGSHIP_STARTER_SLUG).unwrap().summary.current_version, 2);
    assert_eq!(db.get_explainer("binary-and-logic-arcade").unwrap().summary.current_version, 2);
    assert_eq!(db.get_explainer("printing-press-revolution").unwrap().summary.current_version, 2);
    assert_eq!(db.get_explainer("rhetoric-and-argument").unwrap().summary.current_version, 2);
    assert_eq!(db.get_explainer("slope-and-derivatives").unwrap().summary.current_version, 2);

    db.seed_starter_lessons(|_, _, _| panic!("already current")).unwrap();
}
