//! Guards for open explainer kinds (A1 + Ruling 1), conversation trails (A2-A5), and RANGE T10.

use std::path::Path;

use db::DidactumDb;
use rusqlite::{Connection, Transaction, TransactionBehavior};

const MIGRATIONS_V13: [&str; 13] = [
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
    include_str!("../migrations/013_flashcards_explainer_due.sql"),
];

fn build_v13_db(path: &Path) -> Connection {
    let conn = Connection::open(path).expect("open raw");
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")
        .expect("pragmas");
    for sql in &MIGRATIONS_V13 {
        conn.execute_batch(sql).expect("migration");
    }
    conn.execute_batch("PRAGMA user_version = 13;")
        .expect("user_version");
    conn
}

#[test]
fn a1_good_edit_and_broken_edits_undone_on_bundled_sqlite() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Good edit via DidactumDb::open on a v13 library
    let good_path = dir.path().join("good.db");
    {
        let conn = build_v13_db(&good_path);
        conn.execute_batch(
            "INSERT INTO explainers (id, slug, title, kind, tags_json, current_version, body_text, created_at, updated_at)
                VALUES ('e1', 'waves', 'Waves', 'lesson', '[]', 2, 'waves body', 100, 200);
             INSERT INTO explainers (id, slug, title, kind, tags_json, current_version, body_text, created_at, updated_at)
                VALUES ('e-board', 'board1', 'Board 1', 'lesson', '[\"stage\"]', 1, 'board body', 100, 100);
             INSERT INTO explainers (id, slug, title, kind, tags_json, current_version, body_text, created_at, updated_at)
                VALUES ('e-deck', 'deck1', 'Deck 1', 'lesson', '[\"slideshow\"]', 1, 'deck body', 100, 100);
             INSERT INTO explainer_versions (id, explainer_id, version, note, body_text, created_at)
                VALUES ('v1', 'e1', 1, 'v1', 'v1 body', 100),
                       ('v2', 'e1', 2, 'v2', 'v2 body', 200);
             INSERT INTO flashcards (id, explainer_id, front, back, due_at, created_at, updated_at)
                VALUES ('f1', 'e1', 'Q', 'A', 100, 100, 100);",
        )
        .expect("seed");
    }

    let db = DidactumDb::open(&good_path).expect("open upgrades v13 -> v14");
    drop(db);

    let conn = Connection::open(&good_path).expect("reopen raw");
    conn.execute_batch("PRAGMA foreign_keys = ON;").expect("fk");
    let uv: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("uv");
    assert_eq!(uv, 14);
    let board_kind: String = conn
        .query_row("SELECT kind FROM explainers WHERE id = 'e-board'", [], |r| r.get(0))
        .expect("board kind");
    assert_eq!(board_kind, "board");
    let deck_kind: String = conn
        .query_row("SELECT kind FROM explainers WHERE id = 'e-deck'", [], |r| r.get(0))
        .expect("deck kind");
    assert_eq!(deck_kind, "slideshow");
    // Raw insert of a new kind succeeds
    conn.execute(
        "INSERT INTO explainers (id, slug, title, kind, created_at, updated_at)
         VALUES ('e-nb', 'nb1', 'NB', 'notebook', 300, 300)",
        [],
    )
    .expect("new kind inserts");
    // difficulty CHECK still holds
    assert!(
        conn.execute(
            "INSERT INTO explainers (id, slug, title, kind, difficulty, created_at, updated_at)
             VALUES ('e-bad', 'bad', 'Bad', 'notebook', 'bogus', 300, 300)",
            [],
        )
        .is_err(),
        "difficulty CHECK must still hold"
    );
    let versions: i64 = conn
        .query_row("SELECT COUNT(*) FROM explainer_versions", [], |r| r.get(0))
        .expect("versions");
    let cards: i64 = conn
        .query_row("SELECT COUNT(*) FROM flashcards", [], |r| r.get(0))
        .expect("cards");
    assert_eq!((versions, cards), (2, 1));
    let ic: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .expect("ic");
    assert_eq!(ic, "ok");
    let fk: i64 = conn
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0))
        .expect("fk");
    assert_eq!(fk, 0);

    // 2. Broken edits undone inside the migration transaction with schema & every row intact
    let broken_path = dir.path().join("broken.db");
    let original_sql: String = {
        let conn = build_v13_db(&broken_path);
        conn.execute_batch(
            "INSERT INTO explainers (id, slug, title, kind, current_version, body_text, created_at, updated_at)
                VALUES ('e1', 'waves', 'Waves', 'lesson', 1, 'waves body', 100, 100);
             INSERT INTO explainer_versions (id, explainer_id, version, note, body_text, created_at)
                VALUES ('v1', 'e1', 1, 'v1', 'v1 body', 100);
             INSERT INTO flashcards (id, explainer_id, front, back, due_at, created_at, updated_at)
                VALUES ('f1', 'e1', 'Q', 'A', 100, 100, 100);",
        )
        .expect("seed broken");
        conn.query_row(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'explainers'",
            [],
            |r| r.get(0),
        )
        .expect("orig sql")
    };

    let broken_edits = [
        ("malformed SQL", "CREATE TABLE explainers (BROKEN SYNTAX".to_string()),
        (
            "altered columns",
            original_sql
                .replace(" CHECK (kind IN ('lesson', 'quiz', 'flashcards', 'explainer', 'cheatsheet'))", "")
                .replace("body_text TEXT NOT NULL DEFAULT '',", ""),
        ),
        ("check still present", original_sql.clone()),
    ];

    for (label, bad_sql) in broken_edits {
        let conn = Connection::open(&broken_path).expect("open broken");
        conn.execute_batch("PRAGMA foreign_keys = ON;").expect("fk");
        {
            let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate).expect("tx");
            let res = db::trail::apply_explainer_schema_edit(&tx, &bad_sql);
            assert!(res.is_err(), "{label}: broken edit must fail");
            // Drop tx without commit -> rolls back the whole migration transaction.
        }
        drop(conn);

        // Reopen and verify schema and every row are completely intact.
        let verify = Connection::open(&broken_path).expect("reopen verify");
        let sql_after: String = verify
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'explainers'",
                [],
                |r| r.get(0),
            )
            .expect("sql after");
        assert_eq!(sql_after, original_sql, "{label}: schema must be unchanged");
        let uv: i64 = verify
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("uv");
        assert_eq!(uv, 13, "{label}: user_version must stay 13");
        let counts: (i64, i64, i64) = (
            verify.query_row("SELECT COUNT(*) FROM explainers", [], |r| r.get(0)).expect("e"),
            verify.query_row("SELECT COUNT(*) FROM explainer_versions", [], |r| r.get(0)).expect("v"),
            verify.query_row("SELECT COUNT(*) FROM flashcards", [], |r| r.get(0)).expect("f"),
        );
        assert_eq!(counts, (1, 1, 1), "{label}: every row must remain intact");
        let ic: String = verify
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("ic");
        assert_eq!(ic, "ok", "{label}: integrity_check");
        let fk: i64 = verify
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0))
            .expect("fk");
        assert_eq!(fk, 0, "{label}: foreign_key_check");
    }
}
