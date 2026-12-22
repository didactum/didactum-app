//! WAL mode, synchronous=NORMAL durability, migration 013 due-card index, and concurrent access tests.

use std::sync::{Arc, Barrier};
use std::thread;

use db::{CreateExplainerInput, DidactumDb, NewFlashcard};
use protocol::types::{FlashcardRating, SearchQuery};
use rusqlite::Connection;

const PRE_INDEX_MIGRATIONS: [&str; 12] = [
    include_str!("../migrations/001_init.sql"),
    include_str!("../migrations/002_telemetry_queue.sql"),
    include_str!("../migrations/003_syllabus.sql"),
    include_str!("../migrations/004_telemetry_diagnostics.sql"),
    include_str!("../migrations/005_misconceptions.sql"),
    include_str!("../migrations/006_attachment_source_app.sql"),
    include_str!("../migrations/007_session_checkpoints.sql"),
    include_str!("../migrations/008_soft_delete.sql"),
    include_str!("../migrations/009_source_work.sql"),
    include_str!("../migrations/010_telemetry_ledger.sql"),
    include_str!("../migrations/011_syllabus_target_date.sql"),
    include_str!("../migrations/012_study_sessions.sql"),
];

#[test]
fn file_backed_db_uses_wal_with_normal_sync_and_checkpoints_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("didactum.db");
    let db = DidactumDb::open(&path).expect("open db");

    let (journal_mode, synchronous) = db.writer_wal_sync_mode().expect("query pragmas");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(synchronous, 1, "expected PRAGMA synchronous = NORMAL (1), got {synchronous}");

    db.create_explainer(CreateExplainerInput {
        title: "WAL Sync Check".to_string(),
        html_body: "<p>body</p>".to_string(),
        ..Default::default()
    })
    .expect("write explainer");

    db.checkpoint().expect("checkpoint WAL");

    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    assert_eq!(std::fs::metadata(&wal).expect("wal meta").len(), 0);
}

#[test]
fn migration_013_preserves_existing_cards_and_indexes_due_counts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("legacy_v12.db");

    {
        let conn = Connection::open(&path).expect("open raw");
        conn.execute_batch("PRAGMA journal_mode = WAL;").expect("wal");
        for sql in PRE_INDEX_MIGRATIONS {
            conn.execute_batch(sql).expect("apply pre-index migration");
        }
        conn.execute_batch(
            "INSERT INTO explainers (id, slug, title, kind, body_text, created_at, updated_at)
                 VALUES ('e1', 'calculus', 'Calculus', 'lesson', 'derivatives', 10, 10);
             INSERT INTO explainer_fts (explainer_id, title, summary, tags, subject_name, topic_name, body)
                 VALUES ('e1', 'Calculus', '', '', '', '', 'derivatives');
             INSERT INTO flashcards (id, explainer_id, front, back, hint, ease_factor, interval_days, repetitions, lapses, due_at, last_reviewed_at, created_at, updated_at)
                 VALUES ('c-due', 'e1', 'd/dx x^2', '2x', 'power rule', 2.6, 4, 2, 0, 50, 40, 10, 40),
                        ('c-later', 'e1', 'd/dx sin x', 'cos x', NULL, 2.5, 10, 3, 0, 9999999999, 40, 10, 40);
             INSERT INTO flashcards_fts (flashcard_id, explainer_id, front, back, hint)
                 VALUES ('c-due', 'e1', 'd/dx x^2', '2x', 'power rule'),
                        ('c-later', 'e1', 'd/dx sin x', 'cos x', '');
             PRAGMA user_version = 12;",
        )
        .expect("seed v12 data");
    }

    let db = DidactumDb::open(&path).expect("upgrade to v13");

    let detail = db.get_explainer("e1").expect("get_explainer");
    assert_eq!(detail.flashcards.len(), 2, "existing flashcards must survive migration 013");
    assert_eq!(detail.summary.due_cards, 1, "only c-due should count as due");

    let c_due = detail.flashcards.iter().find(|c| c.id == "c-due").expect("c-due present");
    assert_eq!(c_due.front, "d/dx x^2");
    assert_eq!(c_due.back, "2x");
    assert_eq!(c_due.hint.as_deref(), Some("power rule"));
    assert_eq!((c_due.repetitions, c_due.interval_days), (2, 4));

    let listed = db.list_explainers(&SearchQuery::default()).expect("list_explainers");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].due_cards, 1);

    let rated = db.rate_flashcard("c-due", FlashcardRating::Good).expect("rate existing card");
    assert_eq!(rated.repetitions, 3);
    drop(db);

    let conn = Connection::open(&path).expect("open upgraded raw");
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert!(
        user_version >= 13,
        "expected user_version >= 13 after migration 013, got {user_version}"
    );

    // Verify EXPLAIN QUERY PLAN uses idx_flashcards_explainer_due for both list_explainers and get_explainer due subqueries.
    for query in [
        "EXPLAIN QUERY PLAN
         SELECT e.id,
                (SELECT COUNT(*) FROM flashcards f WHERE f.explainer_id = e.id AND f.due_at <= 1000) AS due_cards
         FROM explainers e
         ORDER BY e.pinned DESC, e.updated_at DESC
         LIMIT 50",
        "EXPLAIN QUERY PLAN
         SELECT e.id,
                (SELECT COUNT(*) FROM flashcards f WHERE f.explainer_id = e.id AND f.due_at <= 1000) AS due_cards
         FROM explainers e
         WHERE e.id = 'e1'",
    ] {
        let mut stmt = conn.prepare(query).expect("prepare explain");
        let plan_lines: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(3))
            .expect("query plan")
            .collect::<Result<_, _>>()
            .expect("collect plan");
        assert!(
            plan_lines
                .iter()
                .any(|line| line.contains("idx_flashcards_explainer_due")),
            "expected idx_flashcards_explainer_due in query plan, got: {plan_lines:?}"
        );
    }
}

#[test]
fn concurrent_readers_and_writers_succeed_under_wal_normal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("concurrent.db");
    let db = Arc::new(DidactumDb::open(&path).expect("open"));

    let seed = db
        .create_explainer(CreateExplainerInput {
            title: "Seed Lesson".to_string(),
            subject: Some("Math".to_string()),
            html_body: "<p>seed content</p>".to_string(),
            ..Default::default()
        })
        .expect("seed explainer");
    db.add_flashcards(
        &seed.summary.id,
        vec![NewFlashcard {
            front: "1+1".to_string(),
            back: "2".to_string(),
            hint: None,
        }],
    )
    .expect("seed card");

    let threads = 6;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for tid in 0..threads {
        let db = Arc::clone(&db);
        let barrier = Arc::clone(&barrier);
        let seed_id = seed.summary.id.clone();
        handles.push(thread::spawn(move || {
            barrier.wait();
            if tid < 2 {
                for iter in 0..10 {
                    let detail = db
                        .create_explainer(CreateExplainerInput {
                            title: format!("Concurrent {tid}-{iter}"),
                            subject: Some("Math".to_string()),
                            html_body: format!("<p>concurrent body {tid} {iter}</p>"),
                            ..Default::default()
                        })
                        .expect("concurrent create_explainer");
                    db.add_flashcards(
                        &detail.summary.id,
                        vec![NewFlashcard {
                            front: format!("Q {tid}-{iter}"),
                            back: format!("A {tid}-{iter}"),
                            hint: None,
                        }],
                    )
                    .expect("concurrent add_flashcards");
                }
            } else {
                for _ in 0..20 {
                    let listed = db.list_explainers(&SearchQuery::default()).expect("list");
                    assert!(!listed.is_empty());
                    let detail = db.get_explainer(&seed_id).expect("get seed");
                    assert_eq!(detail.flashcards.len(), 1);
                    let _ = db
                        .search(&SearchQuery {
                            q: "concurrent".to_string(),
                            ..Default::default()
                        })
                        .expect("search");
                }
            }
        }));
    }

    for handle in handles {
        handle.join().expect("worker thread panicked");
    }

    let all = db.list_explainers(&SearchQuery::default()).expect("final list");
    assert_eq!(all.len(), 21);
}
