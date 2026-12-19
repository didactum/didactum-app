//! An offline Mac whose clock jumps must not reorder a learner's writes or strand their cards.

use db::{CreateExplainerInput, DidactumDb, NewFlashcard};
use protocol::clock::{with_source, MAX_FORWARD_STEP_SECS};
use protocol::types::FlashcardRating::Good;

const DAY: i64 = 86_400;
const T0: i64 = 1_790_000_000;

fn at<R>(secs: i64, f: impl FnOnce() -> R) -> R {
    with_source(move || secs * 1000, f)
}

fn deck() -> (DidactumDb, String, String) {
    let db = DidactumDb::open_in_memory().unwrap();
    let lesson = at(T0, || {
        db.create_explainer(CreateExplainerInput {
            title: "Skew".to_string(),
            html_body: "<p>x</p>".to_string(),
            ..Default::default()
        })
        .unwrap()
    });
    let id = lesson.summary.id;
    let card = at(T0, || {
        db.add_flashcards(
            &id,
            vec![NewFlashcard { front: "q".into(), back: "a".into(), hint: None }],
        )
        .unwrap()
        .remove(0)
    });
    (db, id, card.id)
}

#[test]
fn reviews_stay_in_order_when_the_clock_runs_backwards() {
    let (db, lesson, card) = deck();
    // Forward, back to 1970 (dead RTC), forward a little, back again.
    let readings = [T0 + DAY, 1_000_000, T0 + DAY / 2, 5, T0 + 2 * DAY];
    let mut last_review = T0;
    let mut last_studied = T0;
    for now in readings {
        let rated = at(now, || db.rate_flashcard(&card, Good).unwrap());
        let reviewed = rated.last_reviewed_at.unwrap();
        assert!(reviewed >= last_review, "review stamped {reviewed} before {last_review}");
        assert!(rated.due_at >= reviewed, "due {} before its review {reviewed}", rated.due_at);
        last_review = reviewed;

        at(now, || db.log_mastery(&lesson, 0.5).unwrap());
        at(now, || db.record_quiz_attempt(&lesson, 1, 2, vec![]).unwrap());
        let summary = db.get_explainer(&lesson).unwrap().summary;
        let studied = summary.last_studied_at.unwrap();
        assert!(studied >= last_studied, "studied {studied} before {last_studied}");
        assert!(summary.updated_at >= studied);
        last_studied = studied;
    }
}

#[test]
fn a_forward_jump_cannot_push_due_dates_years_out() {
    let (db, _, card) = deck();
    let decades_ahead = T0 + 70 * 366 * DAY;
    let rated = at(decades_ahead, || db.rate_flashcard(&card, Good).unwrap());
    let reviewed = rated.last_reviewed_at.unwrap();
    assert!(reviewed <= T0 + MAX_FORWARD_STEP_SECS, "stamp leapt to {reviewed}");
    assert!(rated.due_at <= reviewed + 7 * DAY, "due {} is years out", rated.due_at);
}
