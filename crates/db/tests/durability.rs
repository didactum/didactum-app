//! Durability guards: upgrades from every shipped schema, WAL power loss, search-index parity.

use std::path::{Path, PathBuf};

use db::{AppendMessageInput, CreateExplainerInput, DidactumDb, NewFlashcard, OrganizeExplainerInput, SaveAttachmentInput};
use protocol::types::{FlashcardRating, SearchQuery};
use rusqlite::Connection;

/// The shipped migrations, oldest first: `MIGRATIONS[..n]` is exactly a schema-`n` database.
const MIGRATIONS: [&str; 16] = [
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
    include_str!("../migrations/014_open_kinds.sql"),
    include_str!("../migrations/015_trail.sql"),
    include_str!("../migrations/016_lesson_builds.sql"),
];

const SEED_V1: &str = "
    INSERT INTO subjects (id, slug, name, created_at, updated_at) VALUES ('s1', 'physics', 'Physics', 1, 1);
    INSERT INTO explainers (id, slug, title, kind, subject_id, body_text, created_at, updated_at)
        VALUES ('e1', 'waves', 'Waves', 'lesson', 's1', 'interference fringes', 1, 1);
    INSERT INTO explainer_fts (explainer_id, title, summary, tags, subject_name, topic_name, body)
        VALUES ('e1', 'Waves', '', '', 'Physics', '', 'interference fringes');
    INSERT INTO flashcards (id, explainer_id, front, back, interval_days, repetitions, due_at, created_at, updated_at)
        VALUES ('f1', 'e1', 'What is diffraction?', 'Bending of waves', 6, 2, 1, 1, 1);
    INSERT INTO flashcards_fts (flashcard_id, explainer_id, front, back, hint)
        VALUES ('f1', 'e1', 'What is diffraction?', 'Bending of waves', '');
";

fn raw(path: &Path) -> Connection {
    Connection::open(path).expect("open raw connection")
}

fn int(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).expect(sql)
}

fn tables(conn: &Connection) -> Vec<String> {
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master ORDER BY name").expect("prepare");
    let names = stmt.query_map([], |r| r.get(0)).expect("query");
    names.collect::<Result<_, _>>().expect("names")
}

/// A WAL-mode database as the build that shipped schema `version` left it.
fn fixture(path: &Path, version: usize) {
    let conn = raw(path);
    conn.execute_batch("PRAGMA journal_mode = WAL;").expect("wal");
    for sql in &MIGRATIONS[..version] {
        conn.execute_batch(sql).expect("migration");
    }
    conn.execute_batch(SEED_V1).expect("seed");
    if version >= 2 {
        conn.execute_batch("INSERT INTO telemetry_queue (event_type, payload_json, created_at) VALUES ('app.start', '{}', 1);")
            .expect("seed telemetry");
    }
    if version >= 3 {
        conn.execute_batch("INSERT INTO syllabi (id, name, is_active, created_at) VALUES ('mine', 'My Syllabus', 1, 1);")
            .expect("seed syllabus");
    }
    conn.execute_batch(&format!("PRAGMA user_version = {version};")).expect("version");
}

/// Every search table holds exactly one row per source row, with the source's current text.
fn assert_fts_parity(conn: &Connection) {
    let pairs = [
        (
            "explainer_fts",
            "SELECT explainer_id, title, summary, tags, subject_name, topic_name, body FROM explainer_fts",
            "SELECT e.id, e.title, e.summary,
                    COALESCE((SELECT group_concat(value, ' ') FROM json_each(e.tags_json)), ''),
                    COALESCE(s.name, ''), COALESCE(t.name, ''), e.body_text
             FROM explainers e
             LEFT JOIN subjects s ON s.id = e.subject_id LEFT JOIN topics t ON t.id = e.topic_id
             WHERE e.deleted_at IS NULL",
        ),
        (
            "flashcards_fts",
            "SELECT flashcard_id, explainer_id, front, back, hint FROM flashcards_fts",
            "SELECT f.id, f.explainer_id, f.front, f.back, COALESCE(f.hint, '')
             FROM flashcards f JOIN explainers e ON e.id = f.explainer_id WHERE e.deleted_at IS NULL",
        ),
        (
            "messages_fts",
            "SELECT message_id, conversation_id, content FROM messages_fts",
            "SELECT m.id, m.conversation_id, m.content
             FROM messages m JOIN conversations c ON c.id = m.conversation_id WHERE c.deleted_at IS NULL",
        ),
        (
            "attachments_fts",
            "SELECT attachment_id, conversation_id, filename, extracted_text FROM attachments_fts",
            "SELECT a.id, COALESCE(a.conversation_id, ''), a.filename, COALESCE(a.extracted_text, '')
             FROM attachments a LEFT JOIN conversations c ON c.id = a.conversation_id
             WHERE c.id IS NULL OR c.deleted_at IS NULL",
        ),
    ];
    for (table, indexed, source) in pairs {
        let drift = format!(
            "SELECT (SELECT COUNT(*) FROM ({indexed} EXCEPT {source}))
                  + (SELECT COUNT(*) FROM ({source} EXCEPT {indexed}))
                  + abs((SELECT COUNT(*) FROM ({indexed})) - (SELECT COUNT(*) FROM ({source})))"
        );
        assert_eq!(int(conn, &drift), 0, "{table} drifted from its source table");
    }
}

fn assert_sound(conn: &Connection) {
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).expect("integrity");
    assert_eq!(integrity, "ok");
    assert_eq!(int(conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
    assert_fts_parity(conn);
}

fn assert_upgraded(path: &Path, from: usize) {
    let db = DidactumDb::open(path).expect("upgrade");
    let hits = db
        .search(&SearchQuery { q: "interference".to_string(), ..Default::default() })
        .expect("search");
    assert_eq!(hits.len(), 1, "v{from}: old lesson must stay searchable");
    let card = db.rate_flashcard("f1", FlashcardRating::Good).expect("rate old card");
    assert_eq!((card.repetitions, card.interval_days), (3, 15), "v{from}: review history kept");
    db.enqueue_diagnostic("{}", 2).expect("v4 table usable");
    assert_eq!(db.telemetry_queue_len().expect("len"), i64::from(from >= 2));
    drop(db);

    let conn = raw(path);
    assert_eq!(int(&conn, "PRAGMA user_version"), MIGRATIONS.len() as i64);
    // A v3 learner's own syllabus survives; older ones get the built-in one, once.
    assert_eq!(int(&conn, "SELECT COUNT(*) FROM syllabi"), 1);
    assert_eq!(int(&conn, "SELECT COUNT(*) FROM syllabi WHERE id = 'mine'"), i64::from(from >= 3));
    assert_sound(&conn);
}

#[test]
fn every_shipped_schema_upgrades_to_v13_with_data_intact() {
    for from in 1..=13 {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("didactum.db");
        fixture(&path, from);
        assert_upgraded(&path, from);
    }
}

fn wal_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

/// What is on disk after power loss: the database file and a WAL cut at `wal`'s end, no `-shm`.
fn crashed_copy(db: &[u8], wal: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("didactum.db");
    std::fs::write(&path, db).expect("write db");
    std::fs::write(wal_path(&path), wal).expect("write wal");
    (dir, path)
}

/// Every WAL length worth cutting at: empty, the header, and each frame's middle and end.
fn cut_points(wal: &[u8]) -> Vec<usize> {
    let page = u32::from_be_bytes(wal[8..12].try_into().expect("wal header")) as usize;
    let frame = 24 + page;
    let mut cuts = vec![0, 16, 32];
    for start in (32..wal.len()).step_by(frame) {
        cuts.extend([start + frame / 2, start + frame]);
    }
    cuts
}

#[test]
fn power_loss_during_upgrade_leaves_a_whole_schema_version_that_still_upgrades() {
    for from in 1..=13 {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("didactum.db");
        fixture(&path, from);
        let before = std::fs::read(&path).expect("db bytes");
        // Held open so nothing checkpoints: the whole upgrade stays in the WAL.
        let live = DidactumDb::open(&path).expect("upgrade");
        assert_eq!(std::fs::read(&path).expect("db bytes"), before);
        let wal = std::fs::read(wal_path(&path)).expect("wal bytes");
        drop(live);

        // The object list each whole version has, to compare the survivors against.
        let schemas: Vec<Vec<String>> = (from..=MIGRATIONS.len())
            .map(|v| {
                let conn = Connection::open_in_memory().expect("mem");
                MIGRATIONS[..v].iter().for_each(|sql| conn.execute_batch(sql).expect("migration"));
                tables(&conn)
            })
            .collect();

        for cut in cut_points(&wal) {
            let (_keep, copy) = crashed_copy(&before, &wal[..cut]);
            {
                let conn = raw(&copy);
                let version = int(&conn, "PRAGMA user_version") as usize;
                assert_eq!(tables(&conn), schemas[version - from], "v{from} cut at {cut}: half-applied v{version}");
            }
            assert_upgraded(&copy, from);
        }
    }
}

#[test]
fn a_failed_migration_step_leaves_nothing_behind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("didactum.db");
    // A table squatting on an index name makes v1 fail halfway through.
    raw(&path).execute_batch("CREATE TABLE idx_flashcards_due (x);").expect("squat");
    assert!(DidactumDb::open(&path).is_err());
    let conn = raw(&path);
    assert_eq!(int(&conn, "PRAGMA user_version"), 0);
    assert_eq!(tables(&conn), ["idx_flashcards_due"]);
}

fn lesson(db: &DidactumDb, title: &str) -> String {
    db.create_explainer(CreateExplainerInput {
        title: title.to_string(),
        subject: Some("Physics".to_string()),
        topic: Some("Optics".to_string()),
        tags: vec!["light".to_string(), "waves".to_string()],
        html_body: format!("<p>{title} body</p>"),
        ..Default::default()
    })
    .expect("create explainer")
    .summary
    .id
}

fn card(db: &DidactumDb, explainer: &str) {
    let new = NewFlashcard { front: "front".to_string(), back: "back".to_string(), hint: None };
    db.add_flashcards(explainer, vec![new]).expect("add card");
}

#[test]
fn power_loss_keeps_every_whole_commit_and_drops_the_torn_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("didactum.db");
    let db = DidactumDb::open(&path).expect("open");
    db.checkpoint().expect("checkpoint");
    let base = std::fs::read(&path).expect("db bytes");

    // WAL length after each commit; each commit adds one lesson with its index row.
    let ends: Vec<usize> = (0..8)
        .map(|i| {
            lesson(&db, &format!("Lesson {i}"));
            std::fs::metadata(wal_path(&path)).expect("wal").len() as usize
        })
        .collect();
    let wal = std::fs::read(wal_path(&path)).expect("wal bytes");

    let survivors = |wal: &[u8], expected: usize, what: &str| {
        let (_keep, copy) = crashed_copy(&base, wal);
        drop(DidactumDb::open(&copy).expect(what));
        let conn = raw(&copy);
        assert_eq!(int(&conn, "SELECT COUNT(*) FROM explainers"), expected as i64, "{what}");
        assert_sound(&conn);
    };

    for cut in cut_points(&wal) {
        let whole = ends.iter().filter(|&&end| end <= cut).count();
        survivors(&wal[..cut], whole, &format!("cut at {cut}"));
    }
    // A full-length tail of garbage, as a drive that reordered writes can leave.
    let mut torn = wal.clone();
    torn[ends[6] + 100] ^= 0xFF;
    survivors(&torn, 7, "corrupt last commit");
}

#[test]
fn checkpoint_reports_a_blocked_wal_instead_of_claiming_one_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("didactum.db");
    let db = DidactumDb::open(&path).expect("open");
    let other = raw(&path);
    other.execute_batch("BEGIN;").expect("begin");
    int(&other, "SELECT COUNT(*) FROM explainers");
    lesson(&db, "Written after the other reader's snapshot");

    assert!(db.checkpoint().is_err(), "the WAL could not be folded back");
    other.execute_batch("COMMIT;").expect("commit");
    db.checkpoint().expect("unblocked checkpoint");
    assert_eq!(std::fs::metadata(wal_path(&path)).expect("wal").len(), 0);
}

#[test]
fn search_index_matches_its_source_after_every_kind_of_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("didactum.db");
    let db = DidactumDb::open(&path).expect("open");
    let conn = raw(&path);
    let check = || assert_fts_parity(&conn);

    let a = lesson(&db, "Diffraction");
    let b = lesson(&db, "Refraction");
    card(&db, &a);
    card(&db, &b);
    check();

    db.record_explainer_version(&a, "<p>new body</p>", "v2", Some("New title"), Some("New summary"))
        .expect("version");
    check();
    db.organize_explainer(
        &a,
        OrganizeExplainerInput {
            tags: Some(vec!["retagged".to_string()]),
            topic: Some(Some("Wave Optics".to_string())),
            ..Default::default()
        },
    )
    .expect("organize");
    check();

    let subject = db.upsert_subject("Physics", None, None, None).expect("subject");
    db.rename_subject(&subject.id, "Natural Philosophy").expect("rename subject");
    check();
    let topic = db.upsert_topic(&subject.id, "Optics", None).expect("topic");
    db.rename_topic(&topic.id, "Light").expect("rename topic");
    check();
    db.delete_topic(&topic.id).expect("delete topic");
    check();
    db.delete_subject(&subject.id).expect("delete subject");
    check();

    let chat = db.create_conversation("Chat", None, Some(&a)).expect("conversation");
    let attachment = db
        .save_attachment(SaveAttachmentInput {
            conversation_id: None,
            message_id: None,
            filename: "notes.txt".to_string(),
            mime_type: "text/plain".to_string(),
            byte_size: 5,
            sha256: "0".repeat(64),
            storage_path: "notes.txt".to_string(),
            extracted_text: Some("notes".to_string()),
            page_count: None,
            source_app: None,
        })
        .expect("attachment");
    db.append_message(AppendMessageInput {
        conversation_id: chat.id.clone(),
        role: "user".to_string(),
        content: "explain this".to_string(),
        reasoning: None,
        tool_calls: Vec::new(),
        attachment_ids: vec![attachment.id],
    })
    .expect("message");
    check();

    db.delete_explainer(&a).expect("delete explainer");
    check();
    db.delete_conversation(&chat.id).expect("delete conversation");
    check();
    assert_eq!(int(&conn, "SELECT COUNT(*) FROM explainers WHERE deleted_at IS NULL"), 1);
    db.restore_explainer(&a).expect("restore explainer");
    check();
    db.restore_conversation(&chat.id).expect("restore conversation");
    check();
    assert_eq!(int(&conn, "SELECT COUNT(*) FROM explainers WHERE deleted_at IS NULL"), 2);
    db.purge_explainer(&a).expect("purge explainer");
    check();
    db.purge_conversation(&chat.id).expect("purge conversation");
    check();
    assert_eq!(int(&conn, "SELECT COUNT(*) FROM explainers"), 1);
    for table in ["explainer_fts", "flashcards_fts", "messages_fts", "attachments_fts"] {
        conn.execute_batch(&format!("INSERT INTO {table}({table}) VALUES ('integrity-check');"))
            .expect(table);
    }
}
