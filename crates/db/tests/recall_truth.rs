//! Every study surface reads one due rule and one recall model: the same cards are due, and the
//! same mastery shows, whichever screen a learner looks at.

use db::{retrievability, CreateExplainerInput, DidactumDb, NewFlashcard};
use protocol::clock::with_source;
use protocol::types::{FlashcardRating::Good, SearchHit, SearchQuery, SearchScope};

const DAY: i64 = 86_400;
const T0: i64 = 1_790_000_000;

fn at<R>(secs: i64, f: impl FnOnce() -> R) -> R {
    with_source(move || secs * 1000, f)
}

/// Three cards in a syllabus-filed lesson; the first was reviewed at `T0`, the others never.
fn library() -> (DidactumDb, String, String) {
    let db = DidactumDb::open_in_memory().unwrap();
    let coverage = db.syllabus_coverage().unwrap().expect("standard syllabus is active");
    let subject = coverage.subjects.iter().find(|s| !s.units.is_empty()).unwrap();
    let lesson = at(T0, || {
        db.create_explainer(CreateExplainerInput {
            title: "Optics".to_string(),
            html_body: "<p>x</p>".to_string(),
            subject: Some(subject.name.clone()),
            topic: Some(subject.units[0].name.clone()),
            ..Default::default()
        })
        .unwrap()
    });
    let id = lesson.summary.id;
    let cards = at(T0, || {
        let new = |n: &str| NewFlashcard { front: format!("q {n}"), back: format!("a {n}"), hint: None };
        db.add_flashcards(&id, vec![new("one"), new("two"), new("three")]).unwrap()
    });
    at(T0, || db.rate_flashcard(&cards[0].id, Good).unwrap());
    (db, id, subject.name.clone())
}

fn search(db: &DidactumDb, scope: SearchScope, extra: impl FnOnce(&mut SearchQuery)) -> Vec<SearchHit> {
    let mut query = SearchQuery { scope: Some(scope), due_only: true, ..Default::default() };
    extra(&mut query);
    db.search(&query).unwrap()
}

#[test]
fn every_surface_counts_the_same_due_cards() {
    let (db, id, subject) = library();
    // An hour in, the reviewed card rests for a day; the two unseen cards are due.
    // Ten days in, all three are due.
    for (now, due) in [(T0 + 3_600, 2), (T0 + 10 * DAY, 3)] {
        at(now, || {
            let list = db.list_explainers(&SearchQuery::default()).unwrap();
            let coverage = db.syllabus_coverage().unwrap().unwrap();
            let covered = coverage.subjects.iter().find(|s| s.name == subject).unwrap();
            assert_eq!(db.count_due_flashcards().unwrap(), due, "Dock badge");
            assert_eq!(db.get_study_stats().unwrap().due_flashcards, due, "stats");
            assert_eq!(db.list_due_flashcards(None, None).unwrap().len() as i64, due, "Today session");
            assert_eq!(list[0].due_cards, due, "Library row");
            assert_eq!(db.get_explainer(&id).unwrap().summary.due_cards, due, "lesson page");
            assert_eq!(covered.due_cards, due, "syllabus coverage");
            assert_eq!(search(&db, SearchScope::Explainers, |_| {}).len(), 1, "due-only lessons");
            assert_eq!(search(&db, SearchScope::Flashcards, |_| {}).len() as i64, due, "due-only cards");
        });
    }
}

#[test]
fn every_surface_shows_the_same_faded_mastery() {
    let (db, id, subject) = library();
    let now = T0 + 10 * DAY;
    at(now, || {
        // Nothing has faded at the moment of review, so that reading is the stored score.
        let stored = at(T0, || db.get_explainer(&id).unwrap().summary.mastery_score);
        assert!(stored > 0.0);
        let card = db.list_due_flashcards(None, None).unwrap().into_iter().find(|c| c.last_reviewed_at.is_some()).unwrap();
        let live = stored * retrievability(card.interval_days, card.last_reviewed_at, now);
        assert!(live < stored * 0.5, "ten days past a one-day interval has faded: {live} vs {stored}");

        let near = |a: f64| assert!((a - live).abs() < 1e-9, "{a} != {live}");
        near(db.list_explainers(&SearchQuery::default()).unwrap()[0].mastery_score);
        near(db.get_explainer(&id).unwrap().summary.mastery_score);
        near(db.get_study_stats().unwrap().average_mastery);
        let coverage = db.syllabus_coverage().unwrap().unwrap();
        near(coverage.subjects.iter().find(|s| s.name == subject).unwrap().avg_mastery);
        near(search(&db, SearchScope::Explainers, |_| {})[0].mastery_score.unwrap());
        near(search(&db, SearchScope::Flashcards, |_| {})[0].mastery_score.unwrap());

        // The mastery filter judges the number the Library shows, not the stale stored one.
        let kept = |max: f64| search(&db, SearchScope::Explainers, |q| q.max_mastery = Some(max)).len();
        assert_eq!(kept(live + 1e-6), 1);
        assert_eq!(kept(live - 1e-6), 0);
    });
}
