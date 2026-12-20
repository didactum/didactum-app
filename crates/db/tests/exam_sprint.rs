//! Critical-path guards for exam-horizon readiness and the Pre-Exam Sprint queue.

use db::{
    format_target_date, parse_syllabus_outline, parse_target_date, CreateExplainerInput,
    DidactumDb, DueScope, NewFlashcard,
};
use protocol::clock::with_source;
use protocol::types::FlashcardRating::{Easy, Good};

const DAY: i64 = 86_400;
const T0: i64 = 1_797_700_000; // 2026-12-19 ~17:06 UTC

fn at<R>(secs: i64, f: impl FnOnce() -> R) -> R {
    with_source(move || secs * 1000, f)
}

#[test]
fn parse_target_date_roundtrips_calendar_dates_and_rejects_invalid_inputs() {
    let ts = parse_target_date("2026-12-26").unwrap().expect("date");
    assert_eq!(format_target_date(ts), "2026-12-26");
    assert_eq!(parse_target_date("   ").unwrap(), None);
    for bad in ["2026-02-30", "2026-13-01", "next-friday", "0", "-5"] {
        assert!(parse_target_date(bad).is_err(), "expected error for {bad}");
    }
}

#[test]
fn exam_readiness_tracks_target_date_coverage_recall_and_open_traps() {
    let db = DidactumDb::open_in_memory().unwrap();
    let subjects = parse_syllabus_outline("# Physics\n- Kinematics\n- Optics\n", "Physics");
    let syl = db.import_syllabus("AP Physics", &subjects, true).unwrap();
    assert!(db.exam_readiness().unwrap().is_none());

    let target = T0 + 5 * DAY;
    at(T0, || {
        let updated = db.set_syllabus_target_date(&syl.id, Some(target)).unwrap();
        assert_eq!(updated.target_date, Some(target));

        let r0 = db.exam_readiness().unwrap().expect("readiness");
        assert_eq!(r0.days_remaining, 5);
        assert_eq!(r0.readiness_pct, 0);
        assert_eq!(r0.uncovered_units, 2);

        let exp = db
            .create_explainer(CreateExplainerInput {
                title: "Projectile Motion".to_string(),
                html_body: "<p>Motion</p>".to_string(),
                subject: Some("Physics".to_string()),
                topic: Some("Kinematics".to_string()),
                ..Default::default()
            })
            .unwrap();
        let cards = db
            .add_flashcards(
                &exp.summary.id,
                vec![
                    NewFlashcard { front: "vx?".into(), back: "constant".into(), hint: None },
                    NewFlashcard { front: "ay?".into(), back: "-g".into(), hint: None },
                ],
            )
            .unwrap();
        db.rate_flashcard(&cards[0].id, Easy).unwrap(); // interval=4 -> due_at = T0+4d <= target

        let r1 = db.exam_readiness().unwrap().unwrap();
        assert_eq!(r1.coverage_pct, 50);
        assert_eq!(r1.uncovered_units, 1);
        assert_eq!(r1.sprint_count, 2);
        assert!(r1.readiness_pct > r0.readiness_pct);

        let trap = db
            .record_misconception(&exp.summary.id, "Gravity", "Stops at apex", "Always -g")
            .unwrap();
        let r2 = db.exam_readiness().unwrap().unwrap();
        assert_eq!(r2.open_traps, 1);
        assert!(r2.readiness_pct < r1.readiness_pct);

        db.resolve_misconception(&trap.id).unwrap();
        let r3 = db.exam_readiness().unwrap().unwrap();
        assert_eq!(r3.open_traps, 0);
        assert_eq!(r3.readiness_pct, r1.readiness_pct);

        db.set_active_syllabus_target_date(None).unwrap();
        assert!(db.exam_readiness().unwrap().is_none());
        assert!(db.pre_exam_sprint(DueScope::default(), None, None).unwrap().is_empty());
    });
}

#[test]
fn pre_exam_sprint_pulls_forward_post_exam_cards_ordered_by_lowest_retrievability_and_open_traps() {
    let db = DidactumDb::open_in_memory().unwrap();
    let target = T0 + 3 * DAY;

    at(T0, || {
        db.set_active_syllabus_target_date(Some(target)).unwrap();

        let l1 = db
            .create_explainer(CreateExplainerInput {
                title: "Optics".to_string(),
                html_body: "<p>Light</p>".to_string(),
                subject: Some("Physics".to_string()),
                topic: Some("Optics & Waves".to_string()),
                ..Default::default()
            })
            .unwrap()
            .summary
            .id;
        let l2 = db
            .create_explainer(CreateExplainerInput {
                title: "Kinematics".to_string(),
                html_body: "<p>Motion</p>".to_string(),
                subject: Some("Physics".to_string()),
                topic: Some("Mechanics & Motion".to_string()),
                ..Default::default()
            })
            .unwrap()
            .summary
            .id;

        db.record_misconception(&l1, "Snell", "bends away in glass", "bends toward normal")
            .unwrap();

        let l1_cards = db
            .add_flashcards(
                &l1,
                vec![
                    NewFlashcard { front: "post-weak".into(), back: "a".into(), hint: None },
                    NewFlashcard { front: "post-strong".into(), back: "b".into(), hint: None },
                    NewFlashcard { front: "unreviewed-trap".into(), back: "c".into(), hint: None },
                ],
            )
            .unwrap();
        let l2_cards = db
            .add_flashcards(
                &l2,
                vec![NewFlashcard { front: "unreviewed-clean".into(), back: "d".into(), hint: None }],
            )
            .unwrap();

        // Push post-weak to +4d (1st Easy) and post-strong to +30d (Good -> Good -> Easy).
        db.rate_flashcard(&l1_cards[0].id, Easy).unwrap();
        db.rate_flashcard(&l1_cards[1].id, Good).unwrap();
        db.rate_flashcard(&l1_cards[1].id, Good).unwrap();
        db.rate_flashcard(&l1_cards[1].id, Easy).unwrap();

        // Normal SM-2 review only sees the two unreviewed cards; the post-exam cards are hidden.
        let due_ids = db.list_due_flashcards(None, None).unwrap();
        assert_eq!(due_ids.len(), 2);

        let sprint = db.pre_exam_sprint(DueScope::default(), None, None).unwrap();
        let fronts: Vec<&str> = sprint.iter().map(|i| i.card.front.as_str()).collect();
        assert_eq!(
            fronts,
            vec!["unreviewed-trap", "unreviewed-clean", "post-weak", "post-strong"]
        );
        assert!(!sprint[0].pulled_forward && sprint[0].open_traps == 1);
        assert!(!sprint[1].pulled_forward && sprint[1].open_traps == 0);
        assert!(sprint[2].pulled_forward);
        assert!(sprint[3].pulled_forward);
        assert!(sprint[2].retrievability < sprint[3].retrievability);

        let readiness = db.exam_readiness().unwrap().unwrap();
        assert_eq!(readiness.due_before_exam, 2);
        assert_eq!(readiness.pulled_forward, 2);
        assert_eq!(readiness.sprint_count, 4);

        let scoped = db
            .pre_exam_sprint(DueScope { explainer: Some(&l2), ..DueScope::default() }, None, None)
            .unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].card.id, l2_cards[0].id);
    });
}
