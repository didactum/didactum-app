//! Two Macs study the same learner offline, then meet: nothing is lost or doubled, in either order.

use db::{Archive, CreateExplainerInput, DidactumDb, NewFlashcard};
use protocol::types::FlashcardRating::{Again, Easy, Good};
use serde_json::json;

fn origin() -> (DidactumDb, Archive) {
    let db = DidactumDb::open_in_memory().unwrap();
    db.create_explainer(CreateExplainerInput {
        title: "Waves".into(),
        slug: Some("waves".into()),
        subject: Some("Physics".into()),
        html_body: "<p>Waves carry energy.</p>".into(),
        ..Default::default()
    })
    .unwrap();
    db.add_flashcards(
        "waves",
        vec![
            NewFlashcard { front: "Define wavelength".into(), back: "Crest to crest".into(), hint: None },
            NewFlashcard { front: "Define frequency".into(), back: "Cycles per second".into(), hint: None },
        ],
    )
    .unwrap();
    let archive = db.export_archive("Maya", None).unwrap();
    (db, archive)
}

fn copy_of(archive: &Archive) -> DidactumDb {
    let db = DidactumDb::open_in_memory().unwrap();
    db.merge_archive(archive, None, None).unwrap();
    db
}

fn card_id(db: &DidactumDb, front: &str) -> String {
    let a = db.export_archive("x", None).unwrap();
    let row = a.flashcards.iter().find(|c| c["front"] == front).unwrap();
    row["id"].as_str().unwrap().to_string()
}

fn counts(a: &Archive) -> (usize, usize, usize, usize) {
    (a.explainers.len(), a.explainer_versions.len(), a.flashcards.len(), a.quiz_attempts.len())
}

#[test]
fn diverged_copies_merge_to_the_same_archive_in_either_order_with_nothing_lost() {
    let (_, base) = origin();
    let home = copy_of(&base);
    let school = copy_of(&base);

    // Home: three reviews of one card, a quiz, a rewritten lesson, a new lesson.
    let wl = card_id(&home, "Define wavelength");
    let freq = card_id(&home, "Define frequency");
    for r in [Good, Good, Easy] {
        home.rate_flashcard(&wl, r).unwrap();
    }
    home.record_quiz_attempt("waves", 3, 4, vec!["amplitude".into()]).unwrap();
    home.record_explainer_version("waves", "<p>Waves, rewritten at home.</p>", "home", None, None).unwrap();
    home.create_explainer(CreateExplainerInput { title: "Optics".into(), subject: Some("Physics".into()), html_body: "<p>Lenses</p>".into(), ..Default::default() }).unwrap();
    // School: one review of the same card, a lapse on the other, its own quiz and version 2.
    school.rate_flashcard(&wl, Good).unwrap();
    school.rate_flashcard(&freq, Again).unwrap();
    school.record_quiz_attempt("waves", 1, 4, vec![]).unwrap();
    school.record_explainer_version("waves", "<p>Waves, rewritten at school.</p>", "school", None, None).unwrap();

    let (a, b) = (home.export_archive("Maya", None).unwrap(), school.export_archive("Maya", None).unwrap());
    let home_reps = home.export_archive("Maya", None).unwrap().flashcards.iter().find(|c| c["id"] == wl.as_str()).unwrap()["repetitions"].as_i64().unwrap();

    let home_first = copy_of(&a);
    home_first.merge_archive(&b, None, None).unwrap();
    let school_first = copy_of(&b);
    school_first.merge_archive(&a, None, None).unwrap();

    let (m1, m2) = (home_first.export_archive("Maya", None).unwrap(), school_first.export_archive("Maya", None).unwrap());
    assert_eq!(serde_json::to_value(&m1).unwrap(), serde_json::to_value(&m2).unwrap(), "merge order must not matter");

    // 2 lessons; versions: v1 + home v2 + school v2 + Optics v1; 2 cards; 2 quiz attempts.
    assert_eq!(counts(&m1), (2, 4, 2, 2));
    let wl_row = m1.flashcards.iter().find(|c| c["id"] == wl.as_str()).unwrap();
    assert_eq!(wl_row["repetitions"].as_i64().unwrap(), home_reps, "furthest review progress survives");
    let lapses = m1.flashcards.iter().find(|c| c["id"] == freq.as_str()).unwrap()["lapses"].as_i64().unwrap();
    assert_eq!(lapses, 1, "the school lapse survives");

    // Merging again changes nothing.
    let again = home_first.merge_archive(&b, None, None).unwrap();
    assert_eq!((again.quiz_attempts_added, again.flashcards_added, again.versions_added), (0, 0, 0));
    assert_eq!(counts(&home_first.export_archive("Maya", None).unwrap()), (2, 4, 2, 2));
}

#[test]
fn a_damaged_archive_changes_nothing_and_a_merge_saves_a_snapshot_first() {
    let (_, base) = origin();
    let local = copy_of(&base);
    local.record_quiz_attempt("waves", 2, 2, vec![]).unwrap();
    let before = serde_json::to_value(local.export_archive("Maya", None).unwrap()).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let blobs = dir.path().join("blobs");
    let mut bad = base.clone();
    bad.quiz_attempts.push(serde_json::from_value(json!({"id":"q-x","explainer_id":base.explainers[0]["id"],"score":1.0,"correct_count":1,"total_count":1,"missed_concepts_json":"[]","created_at":9})).unwrap());
    bad.blobs.push(db::ArchiveBlob { path: "explainers/e/1/a.txt".into(), sha256: "00".repeat(32), size: 1, data: "eA==".into() });
    assert!(local.merge_archive(&bad, Some(&blobs), Some(&dir.path().join("snap"))).is_err());
    assert_eq!(before, serde_json::to_value(local.export_archive("Maya", None).unwrap()).unwrap());

    bad.blobs.clear();
    // Give the traversal blob a valid sha256 for empty bytes so only safe_blob_path rejects it.
    let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    bad.blobs.push(db::ArchiveBlob { path: "../escape".into(), sha256: empty_sha.into(), size: 0, data: String::new() });
    let err = local.merge_archive(&bad, Some(&blobs), None).unwrap_err();
    assert!(err.to_string().contains("path is not allowed"), "expected path refusal, got: {err}");
    assert!(!dir.path().join("escape").exists(), "traversal must never write outside blobs root");

    bad.blobs.clear();
    let report = local.merge_archive(&bad, Some(&blobs), Some(&dir.path().join("snap"))).unwrap();
    assert_eq!(report.quiz_attempts_added, 1);
    let snap = report.snapshot.expect("snapshot path");
    let restored = DidactumDb::open(std::path::Path::new(&snap)).unwrap();
    assert_eq!(restored.export_archive("Maya", None).unwrap().quiz_attempts.len(), 1, "the snapshot predates the merge");
}

#[test]
fn files_travel_with_their_hash_and_a_newer_local_lesson_is_kept() {
    let (src, _) = origin();
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::create_dir_all(from.join("explainers/e1/1")).unwrap();
    std::fs::write(from.join("explainers/e1/1/index.html"), b"<p>one</p>").unwrap();
    let archive = src.export_archive("Maya", Some(&from)).unwrap();
    assert_eq!(archive.blobs.len(), 1);

    let dst = DidactumDb::open_in_memory().unwrap();
    let r = dst.merge_archive(&archive, Some(&to), None).unwrap();
    assert_eq!(r.blobs_added, 1);
    assert_eq!(std::fs::read(to.join("explainers/e1/1/index.html")).unwrap(), b"<p>one</p>");

    dst.record_explainer_version("waves", "<p>Newer here.</p>", "local", None, None).unwrap();
    let mut stale = archive.clone();
    stale.explainers[0]["updated_at"] = json!(1);
    let r = dst.merge_archive(&stale, Some(&to), None).unwrap();
    assert_eq!((r.lessons_updated, r.lessons_kept_newer), (0, 1));
    let local = dst.get_explainer("waves").unwrap();
    assert_eq!(local.summary.current_version, 2);
}

// ---- Fable round 3 regressions -------------------------------------------------------------

use db::ArchiveBlob;
use protocol::types::LinkRelation;
use std::collections::BTreeMap;
use std::path::Path;

fn seeded() -> DidactumDb {
    let db = DidactumDb::open_in_memory().unwrap();
    assert!(db.seed_starter_lessons(|_, _, _| Ok(())).unwrap());
    db
}

fn exp(a: &Archive, slug: &str) -> serde_json::Map<String, serde_json::Value> {
    a.explainers.iter().find(|e| e["slug"] == slug).unwrap().clone()
}

/// version number -> body text, for the lesson `slug`.
fn versions(a: &Archive, slug: &str) -> BTreeMap<i64, String> {
    let id = exp(a, slug)["id"].clone();
    a.explainer_versions
        .iter()
        .filter(|v| v["explainer_id"] == id)
        .map(|v| (v["version"].as_i64().unwrap(), v["body_text"].as_str().unwrap().to_string()))
        .collect()
}

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn blob(path: &str, bytes: &[u8]) -> ArchiveBlob {
    use base64::Engine as _;
    use sha2::Digest as _;
    ArchiveBlob {
        path: path.into(),
        sha256: hex::encode(sha2::Sha256::digest(bytes)),
        size: bytes.len() as u64,
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}

#[test]
fn two_fresh_macs_converge_on_the_same_starter_lessons_without_doubling() {
    let (a, b) = (seeded(), seeded());
    for _ in 0..3 {
        let (ea, eb) = (a.export_archive("Maya", None).unwrap(), b.export_archive("Maya", None).unwrap());
        a.merge_archive(&eb, None, None).unwrap();
        b.merge_archive(&ea, None, None).unwrap();
    }
    let (ea, eb) = (a.export_archive("Maya", None).unwrap(), b.export_archive("Maya", None).unwrap());
    assert_eq!((ea.explainers.len(), eb.explainers.len()), (6, 6));
    assert_eq!((ea.flashcards.len(), ea.explainer_versions.len()), (eb.flashcards.len(), eb.explainer_versions.len()));
    let slugs = |x: &Archive| {
        let mut v = x.explainers.iter().map(|e| e["slug"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        v.sort();
        v
    };
    assert_eq!(slugs(&ea), slugs(&eb));
    assert_eq!(ea.explainer_links.len(), eb.explainer_links.len());
    let again = a.merge_archive(&eb, None, None).unwrap();
    assert_eq!((again.lessons_added, again.lessons_updated, again.lessons_kept_newer, again.versions_added), (0, 0, 0, 0));
}

#[test]
fn a_renumbered_version_brings_its_page_along_and_both_macs_agree_in_either_order() {
    let (_, base) = origin();
    let root = tempfile::tempdir().unwrap();
    let id = base.explainers[0]["id"].as_str().unwrap().to_string();
    let mac = |name: &str, edit: &str| {
        let (db, dir) = (copy_of(&base), root.path().join(name));
        write(&dir, &format!("explainers/{id}/v1/index.html"), "<p>Waves carry energy.</p>");
        db.record_explainer_version("waves", &format!("<p>{edit}</p>"), edit, None, None).unwrap();
        write(&dir, &format!("explainers/{id}/v2/index.html"), &format!("<p>{edit}</p>"));
        (db, dir)
    };
    let (home, hd) = mac("home", "home edit");
    let (school, sd) = mac("school", "school edit");
    let (ha, sa) = (home.export_archive("Maya", Some(&hd)).unwrap(), school.export_archive("Maya", Some(&sd)).unwrap());
    home.merge_archive(&sa, Some(&hd), None).unwrap();
    school.merge_archive(&ha, Some(&sd), None).unwrap();

    let (h, s) = (home.export_archive("Maya", Some(&hd)).unwrap(), school.export_archive("Maya", Some(&sd)).unwrap());
    assert_eq!(serde_json::to_value(&h).unwrap(), serde_json::to_value(&s).unwrap(), "same rows and same files on both Macs");
    let map = versions(&h, "waves");
    assert_eq!(map.len(), 3);
    for (no, body) in &map {
        let page = std::fs::read_to_string(hd.join(format!("explainers/{id}/v{no}/index.html"))).unwrap();
        assert!(page.contains(body.trim()) || *no == 1, "v{no} page matches its version row: {page} / {body}");
        let other = std::fs::read_to_string(sd.join(format!("explainers/{id}/v{no}/index.html"))).unwrap();
        assert_eq!(page, other);
    }
    let cur = exp(&h, "waves")["current_version"].as_i64().unwrap();
    assert_eq!(cur, *map.keys().max().unwrap());
    // The current page exists and the lesson can be edited again.
    assert!(hd.join(format!("explainers/{id}/v{cur}/index.html")).is_file());
    home.record_explainer_version("waves", "<p>third</p>", "third", None, None).unwrap();
}

#[test]
fn a_quiz_attempt_on_one_mac_never_reverts_a_rewrite_on_the_other() {
    let (_, base) = origin();
    let (home, school) = (copy_of(&base), copy_of(&base));
    home.record_explainer_version("waves", "<p>Rewritten at home.</p>", "home", None, None).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    school.record_quiz_attempt("waves", 1, 1, vec![]).unwrap();
    let (ha, sa) = (home.export_archive("Maya", None).unwrap(), school.export_archive("Maya", None).unwrap());
    home.merge_archive(&sa, None, None).unwrap();
    school.merge_archive(&ha, None, None).unwrap();
    for db in [&home, &school] {
        let d = db.get_explainer("waves").unwrap();
        assert_eq!(d.summary.current_version, 2);
        let body = exp(&db.export_archive("Maya", None).unwrap(), "waves")["body_text"].as_str().unwrap().to_string();
        assert!(body.contains("Rewritten at home"), "body: {body}");
        assert_eq!(db.export_archive("Maya", None).unwrap().quiz_attempts.len(), 1);
    }
    home.record_explainer_version("waves", "<p>Again.</p>", "again", None, None).unwrap();
}

#[test]
fn version_numbers_do_not_depend_on_merge_order() {
    let (_, base) = origin();
    let (home, school) = (copy_of(&base), copy_of(&base));
    home.record_explainer_version("waves", "<p>home</p>", "home", None, None).unwrap();
    school.record_explainer_version("waves", "<p>school</p>", "school", None, None).unwrap();
    home.merge_archive(&school.export_archive("Maya", None).unwrap(), None, None).unwrap();
    school.record_explainer_version("waves", "<p>school3</p>", "school3", None, None).unwrap();
    let (a, b) = (home.export_archive("Maya", None).unwrap(), school.export_archive("Maya", None).unwrap());
    let (x, y) = (copy_of(&a), copy_of(&b));
    x.merge_archive(&b, None, None).unwrap();
    y.merge_archive(&a, None, None).unwrap();
    let (x, y) = (x.export_archive("Maya", None).unwrap(), y.export_archive("Maya", None).unwrap());
    assert_eq!(versions(&x, "waves"), versions(&y, "waves"));
    assert_eq!(exp(&x, "waves")["current_version"], exp(&y, "waves")["current_version"]);
}

#[test]
fn a_deleted_lesson_stays_deleted_and_a_later_restore_wins() {
    let (_, base) = origin();
    let (home, school) = (copy_of(&base), copy_of(&base));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    home.delete_explainer("waves").unwrap();
    school.merge_archive(&home.export_archive("Maya", None).unwrap(), None, None).unwrap();
    assert!(school.get_explainer("waves").is_err(), "deleted lessons stay in Recently Deleted");
    let fresh = DidactumDb::open_in_memory().unwrap();
    fresh.merge_archive(&home.export_archive("Maya", None).unwrap(), None, None).unwrap();
    assert!(fresh.get_explainer("waves").is_err());
    std::thread::sleep(std::time::Duration::from_millis(1100));
    home.restore_explainer("waves").unwrap();
    school.merge_archive(&home.export_archive("Maya", None).unwrap(), None, None).unwrap();
    assert!(school.get_explainer("waves").is_ok(), "a restore after the delete wins");
}

#[test]
fn a_merged_card_keeps_its_stage_id_and_a_stage_card_is_not_doubled() {
    let (_, base) = origin();
    let mut staged = base.clone();
    staged.flashcards[0]["stage_uuid"] = json!("stage-1");
    let id = staged.flashcards[0]["id"].as_str().unwrap().to_string();
    let home = copy_of(&staged);
    let school = copy_of(&base);
    school.rate_flashcard(&id, Good).unwrap();
    home.merge_archive(&school.export_archive("Maya", None).unwrap(), None, None).unwrap();
    let merged = home.export_archive("Maya", None).unwrap();
    let card = merged.flashcards.iter().find(|c| c["id"] == id.as_str()).unwrap();
    assert_eq!(card["stage_uuid"], "stage-1");
    assert_eq!(card["repetitions"], 1);
    // The same Stage card arriving under another id folds into the one already here.
    let mut other = staged.clone();
    other.flashcards[0]["id"] = json!("zzzz-other-id");
    home.merge_archive(&other, None, None).unwrap();
    assert_eq!(home.export_archive("Maya", None).unwrap().flashcards.len(), 2);
}

#[test]
fn export_skips_hidden_files_so_the_app_can_merge_its_own_archive() {
    let (src, _) = origin();
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (dir.path().join("a"), dir.path().join("b"));
    write(&from, "explainers/e1/v1/index.html", "<p>one</p>");
    write(&from, "explainers/.DS_Store", "junk");
    write(&from, ".DS_Store", "junk");
    let archive = src.export_archive("Maya", Some(&from)).unwrap();
    assert_eq!(archive.blobs.len(), 1);
    DidactumDb::open_in_memory().unwrap().merge_archive(&archive, Some(&to), None).unwrap();
}

#[test]
fn a_file_failure_rolls_the_database_and_the_files_back() {
    let (_, base) = origin();
    let local = copy_of(&base);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("blobs");
    let before = serde_json::to_value(local.export_archive("Maya", None).unwrap()).unwrap();
    let mut bad = base.clone();
    bad.quiz_attempts.push(serde_json::from_value(json!({"id":"q-x","explainer_id":base.explainers[0]["id"],"score":1.0,"correct_count":1,"total_count":1,"missed_concepts_json":"[]","created_at":9})).unwrap());
    bad.blobs = vec![blob("a", b"file"), blob("a/b", b"under a file")];
    assert!(local.merge_archive(&bad, Some(&root), None).is_err());
    assert_eq!(before, serde_json::to_value(local.export_archive("Maya", None).unwrap()).unwrap());
    assert!(!root.join("a").exists(), "the file written before the failure is removed again");
}

#[test]
fn a_differing_local_file_is_never_overwritten() {
    let (_, base) = origin();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("blobs");
    write(&root, "notes/a.txt", "mine");
    let mut inc = base.clone();
    inc.blobs = vec![blob("notes/a.txt", b"theirs"), blob("notes/b.txt", b"new")];
    let r = DidactumDb::open_in_memory().unwrap().merge_archive(&inc, Some(&root), None).unwrap();
    assert_eq!((r.blobs_kept_local, r.blobs_added), (1, 1));
    assert_eq!(std::fs::read_to_string(root.join("notes/a.txt")).unwrap(), "mine");
}

#[test]
fn mastery_takes_the_higher_and_newer_card_text_wins() {
    let (_, base) = origin();
    let local = copy_of(&base);
    let card = base.flashcards[0]["id"].as_str().unwrap().to_string();
    let mut inc = base.clone();
    inc.explainers[0]["mastery_score"] = json!(0.8);
    local.merge_archive(&inc, None, None).unwrap();
    let m = |db: &DidactumDb| exp(&db.export_archive("x", None).unwrap(), "waves")["mastery_score"].as_f64().unwrap();
    assert!((m(&local) - 0.8).abs() < 1e-9);
    inc.explainers[0]["mastery_score"] = json!(0.1);
    local.merge_archive(&inc, None, None).unwrap();
    assert!((m(&local) - 0.8).abs() < 1e-9, "a lower incoming mastery never lowers it");

    let back = |db: &DidactumDb| {
        db.export_archive("x", None).unwrap().flashcards.iter().find(|c| c["id"] == card.as_str()).unwrap()["back"].as_str().unwrap().to_string()
    };
    let mut newer = base.clone();
    newer.flashcards[0]["back"] = json!("Incoming, newer");
    newer.flashcards[0]["updated_at"] = json!(i64::from(u32::MAX));
    local.merge_archive(&newer, None, None).unwrap();
    assert_eq!(back(&local), "Incoming, newer");
    let mut older = base.clone();
    older.flashcards[0]["back"] = json!("Incoming, older");
    older.flashcards[0]["updated_at"] = json!(1);
    local.merge_archive(&older, None, None).unwrap();
    assert_eq!(back(&local), "Incoming, newer", "an older incoming text never replaces a newer one here");
}

#[test]
fn a_prerequisite_that_would_close_a_loop_is_skipped() {
    let (db, _) = origin();
    db.create_explainer(CreateExplainerInput { title: "Optics".into(), html_body: "<p>Lenses</p>".into(), ..Default::default() }).unwrap();
    let base = db.export_archive("Maya", None).unwrap();
    let (here, there) = (copy_of(&base), copy_of(&base));
    here.link_explainers("waves", "optics", LinkRelation::Prerequisite).unwrap();
    there.link_explainers("optics", "waves", LinkRelation::Prerequisite).unwrap();
    let (ha, ta) = (here.export_archive("Maya", None).unwrap(), there.export_archive("Maya", None).unwrap());
    here.merge_archive(&ta, None, None).unwrap();
    there.merge_archive(&ha, None, None).unwrap();
    let links_of = |d: &DidactumDb| {
        let a = d.export_archive("Maya", None).unwrap();
        let slug: BTreeMap<_, _> = a.explainers.iter().map(|e| (e["id"].as_str().unwrap().to_string(), e["slug"].as_str().unwrap().to_string())).collect();
        a.explainer_links.iter().map(|l| (slug[l["source_id"].as_str().unwrap()].clone(), slug[l["target_id"].as_str().unwrap()].clone())).collect::<Vec<_>>()
    };
    let (lh, lt) = (links_of(&here), links_of(&there));
    assert_eq!(lh.len(), 1);
    assert_eq!(lh, lt, "contradictory prerequisites must converge identically in either order");
    assert_eq!(lh[0], ("optics".into(), "waves".into()));
}

#[test]
fn a_newer_format_archive_is_refused() {
    let (_, base) = origin();
    let mut newer = base.clone();
    newer.version = db::archive::ARCHIVE_VERSION + 1;
    assert!(DidactumDb::open_in_memory().unwrap().merge_archive(&newer, None, None).is_err());
    assert!(Archive::from_bytes(&newer.to_bytes().unwrap()).is_err());
}

#[test]
fn missing_archive_card_column_returns_error_without_poisoning_writer_lock() {
    let (_, base) = origin();
    let local = copy_of(&base);
    let mut bad = base.clone();
    bad.flashcards[0].remove("ease_factor");
    bad.flashcards[0].insert("repetitions".into(), json!(9));
    bad.flashcards[0].insert("last_reviewed_at".into(), json!(999));
    assert!(local.merge_archive(&bad, None, None).is_err(), "missing ease_factor must error cleanly");
    local.record_quiz_attempt("waves", 1, 1, vec![]).expect("writer lock must remain unpoisoned");
}

#[test]
fn same_body_text_with_different_page_bytes_keeps_both_versions_and_converges() {
    let (_, base) = origin();
    let id = base.explainers[0]["id"].as_str().unwrap().to_string();
    let root = tempfile::tempdir().unwrap();
    let (hd, sd) = (root.path().join("home"), root.path().join("school"));
    let (home, school) = (copy_of(&base), copy_of(&base));
    write(&hd, &format!("explainers/{id}/v1/index.html"), "<p>Waves carry energy.</p>");
    write(&sd, &format!("explainers/{id}/v1/index.html"), "<p>Waves carry energy.</p>");
    home.record_explainer_version("waves", "<p>Same words</p><style>p{color:red}</style>", "red", None, None).unwrap();
    write(&hd, &format!("explainers/{id}/v2/index.html"), "<p>Same words</p><style>p{color:red}</style>");
    school.record_explainer_version("waves", "<p>Same words</p><style>p{color:blue}</style>", "blue", None, None).unwrap();
    write(&sd, &format!("explainers/{id}/v2/index.html"), "<p>Same words</p><style>p{color:blue}</style>");
    let (ha, sa) = (home.export_archive("Maya", Some(&hd)).unwrap(), school.export_archive("Maya", Some(&sd)).unwrap());
    home.merge_archive(&sa, Some(&hd), None).unwrap();
    school.merge_archive(&ha, Some(&sd), None).unwrap();
    let (h2, s2) = (home.export_archive("Maya", Some(&hd)).unwrap(), school.export_archive("Maya", Some(&sd)).unwrap());
    assert_eq!(serde_json::to_value(&h2).unwrap(), serde_json::to_value(&s2).unwrap());
    assert_eq!(versions(&h2, "waves").len(), 3, "distinct CSS/quiz pages must not fold away");
}

#[test]
fn same_second_delete_vs_touch_tie_converges_to_deleted() {
    let (_, base) = origin();
    let (mut a, mut b) = (base.clone(), base.clone());
    a.explainers[0]["updated_at"] = json!(500);
    a.explainers[0]["deleted_at"] = json!(500);
    b.explainers[0]["updated_at"] = json!(500);
    b.explainers[0]["deleted_at"] = serde_json::Value::Null;
    let (da, db) = (copy_of(&a), copy_of(&b));
    da.merge_archive(&b, None, None).unwrap();
    db.merge_archive(&a, None, None).unwrap();
    assert_eq!(exp(&da.export_archive("Maya", None).unwrap(), "waves")["deleted_at"], json!(500));
    assert_eq!(exp(&db.export_archive("Maya", None).unwrap(), "waves")["deleted_at"], json!(500));
}

#[test]
fn slug_matched_lesson_remaps_cards_quizzes_and_links() {
    let (a, _) = origin();
    a.create_explainer(CreateExplainerInput { title: "Optics".into(), slug: Some("optics".into()), html_body: "<p>Lenses</p>".into(), ..Default::default() }).unwrap();
    let (b, _) = origin();
    b.create_explainer(CreateExplainerInput { title: "Optics".into(), slug: Some("optics".into()), html_body: "<p>Lenses</p>".into(), ..Default::default() }).unwrap();
    b.add_flashcards("waves", vec![NewFlashcard { front: "Unique school card".into(), back: "Answer".into(), hint: None }]).unwrap();
    b.record_quiz_attempt("waves", 4, 5, vec![]).unwrap();
    b.link_explainers("optics", "waves", LinkRelation::Prerequisite).unwrap();
    a.merge_archive(&b.export_archive("Maya", None).unwrap(), None, None).unwrap();
    let merged = a.export_archive("Maya", None).unwrap();
    let waves_id = exp(&merged, "waves")["id"].as_str().unwrap().to_string();
    let optics_id = exp(&merged, "optics")["id"].as_str().unwrap().to_string();
    assert_eq!(merged.explainers.len(), 2);
    assert!(merged.flashcards.iter().any(|c| c["front"] == "Unique school card" && c["explainer_id"] == waves_id.as_str()));
    assert_eq!(merged.quiz_attempts.len(), 1);
    assert_eq!(merged.quiz_attempts[0]["explainer_id"], waves_id.as_str());
    assert_eq!(merged.explainer_links.len(), 1);
    assert_eq!(merged.explainer_links[0]["source_id"], optics_id.as_str());
    assert_eq!(merged.explainer_links[0]["target_id"], waves_id.as_str());
}

#[test]
fn identical_version_bytes_fold_stage_uuid_matches_and_version_clash_orders_by_created_at_then_lower_number() {
    let (_, base) = origin();
    let id = base.explainers[0]["id"].as_str().unwrap().to_string();
    let root = tempfile::tempdir().unwrap();
    let (hd, sd) = (root.path().join("home"), root.path().join("school"));
    let local = copy_of(&base);
    write(&hd, &format!("explainers/{id}/v1/index.html"), "<p>Waves carry energy.</p>");
    write(&sd, &format!("explainers/{id}/v1/index.html"), "<p>Waves carry energy.</p>");

    // N5: identical v1 row + identical page bytes under a different version id folds into 1 version.
    let mut dup = base.clone();
    dup.explainer_versions[0]["id"] = json!("different-vid-same-content");
    let dup_a = {
        let d = copy_of(&dup);
        d.export_archive("Maya", Some(&sd)).unwrap()
    };
    local.merge_archive(&dup_a, Some(&hd), None).unwrap();
    assert_eq!(versions(&local.export_archive("Maya", Some(&hd)).unwrap(), "waves").len(), 1);

    // N22: same version id with different version numbers keeps the lower number.
    let mut lower = local.export_archive("Maya", Some(&hd)).unwrap();
    let vid = lower.explainer_versions[0]["id"].clone();
    lower.explainer_versions[0]["version"] = json!(1);
    let higher = copy_of(&base);
    let mut hi_arc = higher.export_archive("Maya", None).unwrap();
    hi_arc.explainer_versions[0]["id"] = vid;
    hi_arc.explainer_versions[0]["version"] = json!(5);
    let lo_check = copy_of(&hi_arc);
    lo_check.merge_archive(&lower, None, None).unwrap();
    assert_eq!(versions(&lo_check.export_archive("Maya", None).unwrap(), "waves").keys().copied().collect::<Vec<_>>(), vec![1]);

    // N23: clash at v2 breaks ties by created_at (even if earlier created_at has a higher id).
    let (ca, cb) = (copy_of(&base), copy_of(&base));
    ca.record_explainer_version("waves", "<p>earlier</p>", "e", None, None).unwrap();
    cb.record_explainer_version("waves", "<p>later</p>", "l", None, None).unwrap();
    let (mut ea, mut eb) = (ca.export_archive("Maya", None).unwrap(), cb.export_archive("Maya", None).unwrap());
    let av = ea.explainer_versions.iter_mut().find(|v| v["version"] == 2).unwrap();
    av["id"] = json!("zzz-earlier");
    av["created_at"] = json!(100);
    let bv = eb.explainer_versions.iter_mut().find(|v| v["version"] == 2).unwrap();
    bv["id"] = json!("aaa-later");
    bv["created_at"] = json!(200);
    let m = copy_of(&ea);
    m.merge_archive(&eb, None, None).unwrap();
    let map = versions(&m.export_archive("Maya", None).unwrap(), "waves");
    assert_eq!(map[&2], "earlier");
    assert_eq!(map[&3], "later");

    // N16: same stage_uuid with different id AND different front/back folds into 1 card.
    let mut s1 = base.clone();
    s1.flashcards[0]["stage_uuid"] = json!("stage-match-uuid");
    let stage_db = copy_of(&s1);
    let mut s2 = base.clone();
    s2.flashcards[0]["id"] = json!("card-other-id");
    s2.flashcards[0]["front"] = json!("Reworded front");
    s2.flashcards[0]["back"] = json!("Reworded back");
    s2.flashcards[0]["stage_uuid"] = json!("stage-match-uuid");
    stage_db.merge_archive(&s2, None, None).unwrap();
    assert_eq!(stage_db.export_archive("Maya", None).unwrap().flashcards.len(), 2);
}

#[test]
fn two_phase_rename_swaps_dirs_and_undoes_renames_on_write_failure() {
    let (_, base) = origin();
    let id = base.explainers[0]["id"].as_str().unwrap().to_string();
    let root = tempfile::tempdir().unwrap();
    let hd = root.path().join("home");
    let home = copy_of(&base);
    home.record_explainer_version("waves", "<p>v2 home</p>", "h2", None, None).unwrap();
    home.record_explainer_version("waves", "<p>v3 home</p>", "h3", None, None).unwrap();
    write(&hd, &format!("explainers/{id}/v1/index.html"), "<p>v1</p>");
    write(&hd, &format!("explainers/{id}/v2/index.html"), "<p>v2 home</p>");
    write(&hd, &format!("explainers/{id}/v3/index.html"), "<p>v3 home</p>");

    // N19: force a local v2 dir rename (via earlier clash at v2) followed by an `a`/`a/b` blob failure.
    let mut clash = base.clone();
    let mut ev = home.export_archive("Maya", None).unwrap().explainer_versions.into_iter().find(|v| v["version"] == 2).unwrap();
    ev["id"] = json!("000-earlier-clash");
    ev["created_at"] = json!(1);
    ev["body_text"] = json!("clash earlier");
    clash.explainer_versions.push(ev);
    clash.blobs = vec![blob("a", b"file"), blob("a/b", b"fails")];
    assert!(home.merge_archive(&clash, Some(&hd), None).is_err());
    assert_eq!(std::fs::read_to_string(hd.join(format!("explainers/{id}/v2/index.html"))).unwrap(), "<p>v2 home</p>", "local v2 rename must be undone on IO error");
    assert!(!hd.join("a").exists());

    // N8: true 2-cycle swap (local v2 -> v3 and local v3 -> v2) must park both dirs first.
    let swap_dir = root.path().join("swap");
    let mut arc_local = base.clone();
    arc_local.explainer_versions.push(serde_json::from_value(json!({
        "id": "bbb-v2", "explainer_id": id, "version": 2, "note": "", "body_text": "body-b", "created_at": 200
    })).unwrap());
    arc_local.explainer_versions.push(serde_json::from_value(json!({
        "id": "aaa-v3", "explainer_id": id, "version": 3, "note": "", "body_text": "body-a", "created_at": 100
    })).unwrap());
    let swap_db = copy_of(&arc_local);
    let mut c2 = base.clone();
    c2.explainer_versions.push(serde_json::from_value(json!({
        "id": "aaa-v3", "explainer_id": id, "version": 2, "note": "", "body_text": "body-a", "created_at": 100
    })).unwrap());
    c2.explainer_versions.push(serde_json::from_value(json!({
        "id": "bbb-v2", "explainer_id": id, "version": 3, "note": "", "body_text": "body-b", "created_at": 200
    })).unwrap());
    write(&swap_dir, &format!("explainers/{id}/v2/index.html"), "<p>body-b</p>");
    write(&swap_dir, &format!("explainers/{id}/v3/index.html"), "<p>body-a</p>");
    swap_db.merge_archive(&c2, Some(&swap_dir), None).unwrap();
    assert_eq!(std::fs::read_to_string(swap_dir.join(format!("explainers/{id}/v2/index.html"))).unwrap(), "<p>body-a</p>");
    assert_eq!(std::fs::read_to_string(swap_dir.join(format!("explainers/{id}/v3/index.html"))).unwrap(), "<p>body-b</p>");
}

#[test]
fn next_explainer_version_skips_past_max_stored_when_current_lags() {
    let (_, base) = origin();
    let db = copy_of(&base);
    db.record_explainer_version("waves", "<p>v2</p>", "v2", None, None).unwrap();
    // Simulate current_version lagging behind max stored version (e.g. restored row).
    let mut lagging = db.export_archive("Maya", None).unwrap();
    lagging.explainers[0]["current_version"] = json!(1);
    let db2 = copy_of(&lagging);
    let v = db2.record_explainer_version("waves", "<p>v3</p>", "v3", None, None).unwrap();
    assert_eq!(v.summary.current_version, 3, "next version must advance past max stored version 2, not collide at 2");
}
