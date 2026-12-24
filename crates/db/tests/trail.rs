//! Guards for open explainer kinds (A1 + Ruling 1), conversation trails (A2-A5), and RANGE T10.

use std::collections::HashSet;
use std::path::Path;

use db::{CreateExplainerInput, DidactumDb, Draft, WriteIntent, WriteVerdict};
use protocol::types::{ExplainerKind, SearchQuery, TrailOrigin};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde_json::{json, Value};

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
fn a_v13_library_gets_its_trail_and_open_kinds_with_nothing_lost() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("didactum.db");
    {
        let conn = build_v13_db(&path);
        conn.execute_batch(
            "INSERT INTO explainers (id, slug, title, kind, tags_json, current_version, body_text, created_at, updated_at)
                VALUES ('e1', 'waves', 'Waves', 'lesson', '[]', 2, 'v2 body', 100, 200);
             INSERT INTO explainers (id, slug, title, kind, tags_json, current_version, body_text, created_at, updated_at)
                VALUES ('e-board', 'board1', 'Board 1', 'lesson', '[\"stage\"]', 1, 'board body', 100, 100);
             INSERT INTO explainers (id, slug, title, kind, tags_json, current_version, body_text, created_at, updated_at)
                VALUES ('e-deck', 'deck1', 'Deck 1', 'lesson', '[\"slideshow\"]', 1, 'deck body', 100, 100);
             INSERT INTO explainers (id, slug, title, kind, tags_json, current_version, body_text, created_at, updated_at)
                VALUES ('e-bad-tags', 'bad-tags', 'Bad Tags', 'lesson', 'not-json', 1, 'bad tags body', 100, 100);
             INSERT INTO explainer_fts (explainer_id, title, summary, tags, subject_name, topic_name, body)
                VALUES ('e1', 'Waves', '', '', '', '', 'v2 body'),
                       ('e-board', 'Board 1', '', 'stage', '', '', 'board body'),
                       ('e-deck', 'Deck 1', '', 'slideshow', '', '', 'deck body');
             INSERT INTO explainer_versions (id, explainer_id, version, note, body_text, created_at)
                VALUES ('v1', 'e1', 1, 'v1', 'v1 body', 100),
                       ('v2', 'e1', 2, 'v2', 'v2 body', 200);
             INSERT INTO flashcards (id, explainer_id, front, back, due_at, created_at, updated_at)
                VALUES ('f1', 'e1', 'What is diffraction?', 'Bending of waves', 100, 100, 100);
             INSERT INTO conversations (id, title, active_explainer_id, created_at, updated_at)
                VALUES ('c1', 'Waves chat', 'e1', 90, 210),
                       ('c2', 'Open only', 'e1', 250, 250);
             INSERT INTO messages (id, conversation_id, role, content, tool_calls_json, created_at)
                VALUES ('m1', 'c1', 'assistant', 'Made it',
                        '[{\"id\":\"t1\",\"name\":\"create_explainer\",\"summary\":\"Created\",\"explainerId\":\"e1\",\"ok\":true}]', 110),
                       ('m-bad', 'c1', 'assistant', 'Bad json', 'not-json', 150),
                       ('m-nonutf8', 'c1', 'assistant', 'Bad utf8', CAST(x'5bff5d' AS TEXT), 160),
                       ('m2', 'c1', 'assistant', 'Patched it',
                        '[{\"id\":\"t2\",\"name\":\"patch_explainer\",\"summary\":\"Updated\",\"explainerId\":\"e1\",\"ok\":true},{\"id\":\"t3\",\"name\":\"create_explainer\",\"summary\":\"Gone\",\"explainerId\":\"missing\",\"ok\":true}]', 210);",
        )
        .expect("seed v13");
    }

    // open_read_only on a v13 file never migrates and returns empty trail / no arc.
    let pre_upgrade_lessons: Vec<String> = {
        let ro = DidactumDb::open_read_only(&path).expect("open_read_only v13");
        assert!(ro.list_trail("c1").expect("ro list_trail").is_empty());
        assert!(!ro.trail_has("c1", "e1").expect("ro trail_has"));
        assert_eq!(ro.get_conversation_arc("c1").expect("ro arc"), None);
        let mut ids: Vec<String> = ro
            .list_explainers(&SearchQuery {
                kind: Some(ExplainerKind::Lesson),
                ..Default::default()
            })
            .expect("ro lessons")
            .into_iter()
            .map(|e| e.id)
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(pre_upgrade_lessons, vec!["e-bad-tags", "e-board", "e-deck", "e1"]);

    let db = DidactumDb::open(&path).expect("upgrade v13 -> v15");
    // Relabelled boards and decks read back under their dedicated kinds and stay visible in every view.
    let all_items = db
        .list_explainers(&SearchQuery::default())
        .expect("all library");
    let mut all_ids: Vec<String> = all_items.iter().map(|e| e.id.clone()).collect();
    all_ids.sort();
    assert_eq!(all_ids, pre_upgrade_lessons, "relabelled boards and decks must remain in All Library");

    let kind_of = |id: &str| all_items.iter().find(|e| e.id == id).map(|e| e.kind);
    assert_eq!(kind_of("e1"), Some(ExplainerKind::Lesson));
    assert_eq!(kind_of("e-board"), Some(ExplainerKind::Board));
    assert_eq!(kind_of("e-deck"), Some(ExplainerKind::Slideshow));

    let post_upgrade_lessons = db
        .list_explainers(&SearchQuery {
            kind: Some(ExplainerKind::Lesson),
            ..Default::default()
        })
        .expect("post lessons");
    assert_eq!(
        post_upgrade_lessons.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        vec!["e1", "e-bad-tags"]
    );
    let post_upgrade_boards = db
        .list_explainers(&SearchQuery {
            kind: Some(ExplainerKind::Board),
            ..Default::default()
        })
        .expect("post boards");
    assert_eq!(
        post_upgrade_boards.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        vec!["e-board"]
    );
    let post_upgrade_slideshows = db
        .list_explainers(&SearchQuery {
            kind: Some(ExplainerKind::Slideshow),
            ..Default::default()
        })
        .expect("post slideshows");
    assert_eq!(
        post_upgrade_slideshows.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        vec!["e-deck"]
    );
    assert!(
        db.list_explainers(&SearchQuery {
            kind: Some(ExplainerKind::Explainer),
            ..Default::default()
        })
        .expect("explainer filter")
        .is_empty(),
        "relabelled boards and decks must not leak into Explainer view"
    );

    // Search and concept graph views expose the relabelled board and deck under their real kinds.
    let board_hits = db
        .search(&SearchQuery {
            q: "Board".into(),
            ..Default::default()
        })
        .expect("search board");
    assert!(
        board_hits.iter().any(|h| h.id == "e-board" && h.kind == Some(ExplainerKind::Board)),
        "search must list relabelled board with kind=Board: {board_hits:?}"
    );
    let deck_hits = db
        .search(&SearchQuery {
            q: "Deck".into(),
            ..Default::default()
        })
        .expect("search deck");
    assert!(
        deck_hits.iter().any(|h| h.id == "e-deck" && h.kind == Some(ExplainerKind::Slideshow)),
        "search must list relabelled slideshow with kind=Slideshow: {deck_hits:?}"
    );
    let graph = db.list_concept_graph(None).expect("concept graph");
    assert!(graph.nodes.iter().any(|n| n.id == "e-board" && n.kind == ExplainerKind::Board));
    assert!(graph.nodes.iter().any(|n| n.id == "e-deck" && n.kind == ExplainerKind::Slideshow));
    let t1 = db.list_trail("c1").expect("list c1");
    assert_eq!(t1.len(), 2);
    assert_eq!((t1[0].version, t1[0].origin, t1[0].message_id.as_deref()), (1, TrailOrigin::Made, Some("m1")));
    assert_eq!((t1[1].version, t1[1].origin, t1[1].message_id.as_deref()), (2, TrailOrigin::Made, Some("m2")));

    let t2 = db.list_trail("c2").expect("list c2");
    assert_eq!(t2.len(), 1);
    assert_eq!((t2[0].version, t2[0].origin, t2[0].message_id.as_deref()), (2, TrailOrigin::Opened, None));
    drop(db);

    let conn = Connection::open(&path).expect("raw reopen");
    conn.execute_batch("PRAGMA foreign_keys = ON;").expect("fk");
    let uv: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).expect("uv");
    assert_eq!(uv, 16);
    let versions: i64 = conn.query_row("SELECT COUNT(*) FROM explainer_versions WHERE explainer_id = 'e1'", [], |r| r.get(0)).expect("versions");
    let cards: i64 = conn.query_row("SELECT COUNT(*) FROM flashcards WHERE explainer_id = 'e1'", [], |r| r.get(0)).expect("cards");
    assert_eq!((versions, cards), (2, 1));
    let v1_title: Option<String> = conn
        .query_row("SELECT title FROM explainer_versions WHERE id = 'v1'", [], |r| r.get(0))
        .expect("v1 title");
    let v2_title: Option<String> = conn
        .query_row("SELECT title FROM explainer_versions WHERE id = 'v2'", [], |r| r.get(0))
        .expect("v2 title");
    assert_eq!((v1_title, v2_title.as_deref()), (None, Some("Waves")));

    // T10 relabel: legacy stage-tagged lesson -> board, slideshow-tagged lesson -> slideshow;
    // unreadable tags_json keeps its kind and does not stop the upgrade.
    let board_kind: String = conn.query_row("SELECT kind FROM explainers WHERE id = 'e-board'", [], |r| r.get(0)).expect("board kind");
    let deck_kind: String = conn.query_row("SELECT kind FROM explainers WHERE id = 'e-deck'", [], |r| r.get(0)).expect("deck kind");
    let bad_tags_kind: String = conn.query_row("SELECT kind FROM explainers WHERE id = 'e-bad-tags'", [], |r| r.get(0)).expect("bad tags kind");
    assert_eq!((board_kind.as_str(), deck_kind.as_str(), bad_tags_kind.as_str()), ("board", "slideshow", "lesson"));

    // Open kinds: raw insert with kind = 'board' succeeds; difficulty CHECK still holds.
    conn.execute(
        "INSERT INTO explainers (id, slug, title, kind, created_at, updated_at)
         VALUES ('e-new', 'new-board', 'New Board', 'board', 300, 300)",
        [],
    )
    .expect("raw board insert");
    assert!(
        conn.execute(
            "INSERT INTO explainers (id, slug, title, kind, difficulty, created_at, updated_at)
             VALUES ('e-bad', 'bad', 'Bad', 'board', 'bogus', 300, 300)",
            [],
        )
        .is_err(),
        "difficulty CHECK must still hold"
    );

    let ic: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).expect("ic");
    assert_eq!(ic, "ok");
    let fk: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).expect("fk");
    assert_eq!(fk, 0);

    // Non-UTF-8 bytes in stored TEXT columns (tags_json, tool_calls_json) must not panic or stop migration 14/15.
    let nonutf8_path = dir.path().join("nonutf8.db");
    {
        let raw = build_v13_db(&nonutf8_path);
        raw.execute_batch(
            "INSERT INTO explainers (id, slug, title, kind, tags_json, created_at, updated_at)
                VALUES ('e-raw', 'e-raw', 'E', 'lesson', CAST(x'5b22ff225d' AS TEXT), 1, 1);
             INSERT INTO conversations (id, title, created_at, updated_at) VALUES ('c-raw', 'C', 1, 1);
             INSERT INTO messages (id, conversation_id, role, content, tool_calls_json, created_at)
                VALUES ('m-raw', 'c-raw', 'assistant', 'x', CAST(x'5bff5d' AS TEXT), 2);",
        )
        .expect("seed non-utf8");
    }
    let _upgraded = DidactumDb::open(&nonutf8_path).expect("upgrade v13 -> v15 with non-utf8 text");
    let raw = Connection::open(&nonutf8_path).expect("reopen non-utf8");
    let nonutf8_kind: String = raw.query_row("SELECT kind FROM explainers WHERE id = 'e-raw'", [], |r| r.get(0)).expect("kind");
    let nonutf8_uv: i64 = raw.query_row("PRAGMA user_version", [], |r| r.get(0)).expect("uv");
    assert_eq!((nonutf8_kind.as_str(), nonutf8_uv), ("lesson", 16));
}

#[test]
fn a_broken_schema_edit_is_undone_with_every_row_intact() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("broken.db");
    let original_sql: String = {
        let conn = build_v13_db(&path);
        conn.execute_batch(
            "INSERT INTO explainers (id, slug, title, kind, current_version, body_text, created_at, updated_at)
                VALUES ('e1', 'waves', 'Waves', 'lesson', 1, 'waves body', 100, 100);
             INSERT INTO explainer_versions (id, explainer_id, version, note, body_text, created_at)
                VALUES ('v1', 'e1', 1, 'v1', 'v1 body', 100);
             INSERT INTO flashcards (id, explainer_id, front, back, due_at, created_at, updated_at)
                VALUES ('f1', 'e1', 'Q', 'A', 100, 100, 100);",
        )
        .expect("seed");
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
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch("PRAGMA foreign_keys = ON;").expect("fk");
        {
            let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate).expect("tx");
            assert!(
                db::trail::apply_explainer_schema_edit(&tx, &bad_sql).is_err(),
                "{label}: broken edit must fail"
            );
        }
        drop(conn);

        let verify = Connection::open(&path).expect("verify");
        let sql_after: String = verify
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'explainers'",
                [],
                |r| r.get(0),
            )
            .expect("sql after");
        assert_eq!(sql_after, original_sql, "{label}: schema must be unchanged");
        let uv: i64 = verify.query_row("PRAGMA user_version", [], |r| r.get(0)).expect("uv");
        assert_eq!(uv, 13, "{label}: user_version must stay 13");
        let counts = (
            verify.query_row("SELECT COUNT(*) FROM explainers", [], |r| r.get::<_, i64>(0)).unwrap(),
            verify.query_row("SELECT COUNT(*) FROM explainer_versions", [], |r| r.get::<_, i64>(0)).unwrap(),
            verify.query_row("SELECT COUNT(*) FROM flashcards", [], |r| r.get::<_, i64>(0)).unwrap(),
        );
        assert_eq!(counts, (1, 1, 1), "{label}: every row intact");
        let ic: String = verify.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(ic, "ok", "{label}: integrity_check");
        let fk: i64 = verify.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).unwrap();
        assert_eq!(fk, 0, "{label}: foreign_key_check");
    }
}

#[test]
fn recording() {
    let db = DidactumDb::open_in_memory().expect("mem");
    let conv = db.create_conversation("Lesson", None, None).expect("conv");
    let exp = db
        .create_explainer(CreateExplainerInput {
            title: "Waves".into(),
            html_body: "<p>v1</p>".into(),
            ..Default::default()
        })
        .expect("exp");
    let eid = exp.summary.id;

    // Made twice on v1 -> one row; Opened after Made -> none.
    let first = db.record_trail(&conv.id, &eid, Some(1), TrailOrigin::Made).expect("made 1");
    assert!(first.is_some());
    assert!(db.record_trail(&conv.id, &eid, Some(1), TrailOrigin::Made).expect("made dup").is_none());
    assert!(db.record_trail(&conv.id, &eid, None, TrailOrigin::Opened).expect("opened after made").is_none());
    assert!(db.trail_has(&conv.id, &eid).expect("trail_has"));

    // v2 rises seq; attach_trail_to_message links unattached Made entries.
    db.record_explainer_version(&eid, "<p>v2</p>", "v2", None, None).expect("v2");
    let second = db.record_trail(&conv.id, &eid, Some(2), TrailOrigin::Made).expect("made 2").expect("some");
    assert_eq!(second.seq, 2);
    assert_eq!(db.attach_trail_to_message(&conv.id, "msg-1").expect("attach"), 2);
    let entries = db.list_trail(&conv.id).expect("list");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].seq, 1);
    assert_eq!(entries[1].seq, 2);
    assert_eq!(entries[0].message_id.as_deref(), Some("msg-1"));
    assert_eq!(entries[1].message_id.as_deref(), Some("msg-1"));

    // RANGE T10 db functions: arc_json round-trip and conversation_for_artifact.
    assert_eq!(db.get_conversation_arc(&conv.id).expect("arc none"), None);
    let arc = r#"{"goal":"Understand waves","steps":[]}"#;
    db.set_conversation_arc(&conv.id, Some(arc)).expect("set arc");
    assert_eq!(db.get_conversation_arc(&conv.id).expect("arc some").as_deref(), Some(arc));
    assert_eq!(db.conversation_for_artifact(&eid).expect("conv for art").as_deref(), Some(conv.id.as_str()));

    // Soft-deleted explainer lists with deleted=true; purge removes its entries by cascade.
    db.delete_explainer(&eid).expect("soft delete");
    let after_del = db.list_trail(&conv.id).expect("list after del");
    assert_eq!(after_del.len(), 2);
    assert!(after_del.iter().all(|e| e.deleted));
    db.purge_explainer(&eid).expect("purge");
    assert!(db.list_trail(&conv.id).expect("list after purge").is_empty());
}

#[test]
fn a_merge_keeps_each_trail_entry_on_its_page() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("local.db");
    let db = DidactumDb::open(&path).expect("open");
    let exp = db
        .create_explainer(CreateExplainerInput {
            title: "Waves".into(),
            slug: Some("waves".into()),
            html_body: "<p>Waves carry energy.</p>".into(),
            ..Default::default()
        })
        .expect("exp");
    let eid = exp.summary.id;
    let conv = db.create_conversation("Chat", None, None).expect("conv");
    drop(db);

    // Pin the local v1 row id to 'zz-local' so 'aa-incoming' becomes canonical during merge.
    {
        let conn = Connection::open(&path).expect("raw");
        conn.execute(
            "UPDATE explainer_versions SET id = 'zz-local' WHERE explainer_id = ?1 AND version = 1",
            params![eid],
        )
        .expect("pin zz-local");
    }

    let db = DidactumDb::open(&path).expect("reopen");
    db.record_trail(&conv.id, &eid, Some(1), TrailOrigin::Made).expect("record").expect("some");
    let mut incoming = db.export_archive("Maya", None).expect("export");
    assert_eq!(incoming.version, 1, "legacy-only export must be archive version 1");
    assert_eq!(incoming.explainer_versions[0]["title"], json!("Waves"));
    incoming.explainer_versions[0]["id"] = json!("aa-incoming");

    db.merge_archive(&incoming, None, None).expect("merge");
    let entries = db.list_trail(&conv.id).expect("list after merge");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].version, 1);
    let merged_detail = db.get_explainer(&eid).expect("merged detail");
    assert_eq!(merged_detail.versions[0].title.as_deref(), Some("Waves"));

    // Exporting a non-legacy kind bumps archive version to 2.
    drop(db);
    {
        let conn = Connection::open(&path).expect("raw");
        conn.execute("UPDATE explainers SET kind = 'board' WHERE id = ?1", params![eid])
            .expect("set board");
    }
    let db = DidactumDb::open(&path).expect("reopen board");
    let v2_archive = db.export_archive("Maya", None).expect("export v2");
    assert_eq!(v2_archive.version, 2, "export with new kind must be archive version 2");
}

#[test]
#[ignore]
fn a_copy_of_a_real_library_migrates_with_every_row_kept() {
    let copy_path = std::env::var("DIDACTUM_LIBRARY_COPY")
        .expect("set DIDACTUM_LIBRARY_COPY to a copy of a real library");
    let path = Path::new(&copy_path);

    let tables = [
        "explainers",
        "explainer_versions",
        "flashcards",
        "quiz_attempts",
        "conversations",
        "messages",
    ];
    let write_tools = [
        "create_explainer",
        "patch_explainer",
        "update_explainer",
        "create_quiz",
        "create_slideshow",
        "create_flashcards",
    ];

    let (before_counts, expected_convs): (Vec<i64>, HashSet<String>) = {
        let conn = Connection::open(path).expect("open raw copy");
        let counts = tables
            .iter()
            .map(|t| conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0)).unwrap())
            .collect();
        let existing_explainers: HashSet<String> = {
            let mut stmt = conn.prepare("SELECT id FROM explainers").unwrap();
            stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        let mut expected = HashSet::new();
        let mut stmt = conn
            .prepare("SELECT conversation_id, tool_calls_json FROM messages WHERE role = 'assistant'")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap();
        for row in rows {
            let (cid, tc_json) = row.unwrap();
            if let Ok(Value::Array(calls)) = serde_json::from_str::<Value>(&tc_json) {
                for call in calls {
                    let ok = call.get("ok").and_then(Value::as_bool) == Some(true);
                    let name_ok = call
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| write_tools.contains(&n));
                    let eid_ok = call
                        .get("explainerId")
                        .and_then(Value::as_str)
                        .is_some_and(|id| existing_explainers.contains(id));
                    if ok && name_ok && eid_ok {
                        expected.insert(cid.clone());
                    }
                }
            }
        }
        (counts, expected)
    };

    let db = DidactumDb::open(path).expect("migrate real library copy");
    for cid in &expected_convs {
        assert!(
            !db.list_trail(cid).expect("list_trail").is_empty(),
            "conversation {cid} had a successful write call on a live explainer but got no trail entry"
        );
    }
    drop(db);

    let conn = Connection::open(path).expect("reopen raw copy");
    let after_counts: Vec<i64> = tables
        .iter()
        .map(|t| conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0)).unwrap())
        .collect();
    assert_eq!(before_counts, after_counts, "row counts must be unchanged");
    let ic: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(ic, "ok");
}

#[test]
fn a_new_topic_written_over_an_old_lesson_is_saved_beside_it_and_a_twin_becomes_its_next_state() {
    let db = DidactumDb::open_in_memory().expect("mem");
    let conv = db.create_conversation("Science", None, None).expect("conv");
    let photo_html = "<article><h1>Photosynthesis in Plants</h1><p>Green plants absorb sunlight using chlorophyll molecules inside chloroplasts, converting carbon dioxide and water into glucose sugar and releasing oxygen gas into Earth's atmosphere every daytime cycle.</p></article>";
    let lesson = db
        .create_explainer(CreateExplainerInput {
            title: "Photosynthesis in Plants".into(),
            kind: ExplainerKind::Lesson,
            html_body: photo_html.into(),
            ..Default::default()
        })
        .expect("lesson");
    let lid = lesson.summary.id;
    db.record_trail(&conv.id, &lid, Some(1), TrailOrigin::Made)
        .expect("trail");

    // 1. Unrelated text and title as Update (same kind family) -> SaveAsNew.
    let rome_html = "<article><h1>Roman Aqueduct Engineering</h1><p>Ancient Roman engineers designed arched stone bridges and gentle gravity gradients across rugged valleys to carry clean mountain spring water into bustling urban bathhouses and fountains.</p></article>";
    let unrelated = db
        .judge_write(
            Some(&conv.id),
            WriteIntent::Update { explainer_id: &lid },
            &Draft {
                kind: ExplainerKind::Lesson,
                title: Some("Roman Aqueduct Engineering"),
                html: rome_html,
            },
        )
        .expect("judge unrelated");
    assert_eq!(
        unrelated,
        WriteVerdict::SaveAsNew {
            instead_of_title: "Photosynthesis in Plants".into()
        }
    );

    // Other kind family as Update -> SaveAsNew.
    let other_kind = db
        .judge_write(
            Some(&conv.id),
            WriteIntent::Update { explainer_id: &lid },
            &Draft {
                kind: ExplainerKind::Quiz,
                title: Some("Photosynthesis Quiz"),
                html: photo_html,
            },
        )
        .expect("judge other kind");
    assert_eq!(
        other_kind,
        WriteVerdict::SaveAsNew {
            instead_of_title: "Photosynthesis in Plants".into()
        }
    );

    // 2. A reworded take on the same topic as Update (Lesson/Explainer share a family) -> AsAsked.
    let reworded_html = "<article><h1>Photosynthesis Basics</h1><p>Chloroplasts in green plants capture sunlight with chlorophyll, turning water and carbon dioxide into glucose sugar while releasing oxygen gas during daylight hours.</p></article>";
    let reworded = db
        .judge_write(
            Some(&conv.id),
            WriteIntent::Update { explainer_id: &lid },
            &Draft {
                kind: ExplainerKind::Explainer,
                title: Some("Photosynthesis Basics"),
                html: reworded_html,
            },
        )
        .expect("judge reworded");
    assert_eq!(reworded, WriteVerdict::AsAsked);

    // 3. The same text as New in the same conversation -> SaveAsUpdate; with no conversation -> AsAsked.
    let twin_in_conv = db
        .judge_write(
            Some(&conv.id),
            WriteIntent::New,
            &Draft {
                kind: ExplainerKind::Lesson,
                title: Some("How Plants Make Glucose"),
                html: photo_html,
            },
        )
        .expect("judge twin");
    assert_eq!(
        twin_in_conv,
        WriteVerdict::SaveAsUpdate {
            explainer_id: lid.clone(),
            title: "Photosynthesis in Plants".into()
        }
    );

    let twin_no_conv = db
        .judge_write(
            None,
            WriteIntent::New,
            &Draft {
                kind: ExplainerKind::Lesson,
                title: Some("How Plants Make Glucose"),
                html: photo_html,
            },
        )
        .expect("judge twin without conv");
    assert_eq!(twin_no_conv, WriteVerdict::AsAsked);
}
