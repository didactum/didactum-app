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
