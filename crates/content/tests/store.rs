use std::collections::HashSet;
use std::os::unix::fs::{symlink, PermissionsExt};

use content::{BlobStore, ContentError};
use protocol::constants::limits;

fn file(path: &str, body: &str) -> (String, Vec<u8>) {
    (path.to_string(), body.as_bytes().to_vec())
}

fn open(dir: &tempfile::TempDir) -> BlobStore {
    BlobStore::open(dir.path().join("store"))
        .expect("open store")
        .with_keep_free(0)
}

#[test]
fn versions_and_attachments_round_trip_and_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp);

    let written = store
        .write_explainer_files(
            "exp1",
            1,
            &[file("index.html", "<p>v1</p>"), file("a/b/data.json", "{}")],
        )
        .unwrap();
    assert_eq!(written.len(), 2);
    assert_eq!(written[0].content_type, "text/html; charset=utf-8");
    assert_eq!(written[0].byte_size, 9);
    assert_eq!(written[0].sha256.len(), 64);

    let listed = store.list_explainer_files("exp1", 1).unwrap();
    let paths: Vec<&str> = listed.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["a/b/data.json", "index.html"]);

    // Rewriting a version replaces it as a whole.
    store
        .write_explainer_files("exp1", 1, &[file("index.html", "<p>again</p>")])
        .unwrap();
    let blob = store.read_explainer_file("exp1", 1, "index.html").unwrap();
    assert_eq!(blob.bytes, b"<p>again</p>");
    assert!(matches!(
        store.read_explainer_file("exp1", 1, "a/b/data.json"),
        Err(ContentError::NotFound(_))
    ));
    let leftovers: Vec<_> = std::fs::read_dir(tmp.path().join("store/explainers/exp1"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers, ["v1"]);

    store.write_attachment("att1", "notes.txt", b"one").unwrap();
    store.write_attachment("att1", "notes.txt", b"two").unwrap();
    assert_eq!(
        store.read_attachment("att1", "notes.txt").unwrap().bytes,
        b"two"
    );
    store.delete_attachment("att1").unwrap();
    store.delete_attachment("att1").unwrap();
    assert!(matches!(
        store.read_attachment("att1", "notes.txt"),
        Err(ContentError::NotFound(_))
    ));
    assert!(!tmp.path().join("store/attachments/att1").exists());

    store.delete_explainer("exp1").unwrap();
    store.delete_explainer("exp1").unwrap();
    assert!(matches!(
        store.read_explainer_file("exp1", 1, "index.html"),
        Err(ContentError::NotFound(_))
    ));
}

#[test]
fn symlinks_are_never_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp);
    let root = tmp.path().join("store");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(outside.join("v1")).unwrap();
    std::fs::write(outside.join("v1/secret.txt"), "secret").unwrap();
    std::fs::write(outside.join("secret.txt"), "secret").unwrap();

    store
        .write_explainer_files("exp1", 1, &[file("index.html", "ok")])
        .unwrap();
    store.write_attachment("att1", "keep.txt", b"ok").unwrap();

    // A symlinked file, a symlinked sub-directory and a symlinked explainer directory.
    symlink(
        outside.join("secret.txt"),
        root.join("explainers/exp1/v1/leak.txt"),
    )
    .unwrap();
    symlink(&outside, root.join("explainers/exp1/v1/dir")).unwrap();
    symlink(&outside, root.join("explainers/evil")).unwrap();
    symlink(
        outside.join("secret.txt"),
        root.join("attachments/att1/leak.txt"),
    )
    .unwrap();
    symlink(&outside, root.join("attachments/evil")).unwrap();

    let forbidden = |r: Result<_, ContentError>| matches!(r, Err(ContentError::Forbidden(_)));
    assert!(forbidden(
        store.read_explainer_file("exp1", 1, "leak.txt").map(drop)
    ));
    assert!(forbidden(
        store
            .read_explainer_file("exp1", 1, "dir/secret.txt")
            .map(drop)
    ));
    assert!(forbidden(
        store.read_explainer_file("evil", 1, "secret.txt").map(drop)
    ));
    assert!(forbidden(store.list_explainer_files("exp1", 1).map(drop)));
    assert!(forbidden(
        store.read_attachment("att1", "leak.txt").map(drop)
    ));
    assert!(forbidden(
        store.write_attachment("att1", "leak.txt", b"pwn").map(drop)
    ));
    assert!(forbidden(
        store.write_attachment("evil", "new.txt", b"pwn").map(drop)
    ));
    assert!(forbidden(
        store
            .write_explainer_files("evil", 2, &[file("index.html", "pwn")])
            .map(drop)
    ));
    assert!(forbidden(store.delete_explainer("evil")));

    // Deleting the explainer removes the links inside it but not what they point at.
    store.delete_explainer("exp1").unwrap();
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.txt")).unwrap(),
        "secret"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("v1/secret.txt")).unwrap(),
        "secret"
    );
    assert!(!outside.join("new.txt").exists());
    assert!(!outside.join("v2").exists());

    // The root itself may not be a symlink.
    symlink(&outside, tmp.path().join("rootlink")).unwrap();
    assert!(matches!(
        BlobStore::open(tmp.path().join("rootlink")),
        Err(ContentError::Forbidden(_))
    ));
}

#[test]
fn traversal_limits_and_disk_guard_are_enforced() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp);
    let bad = |r: Result<_, ContentError>| matches!(r, Err(ContentError::BadPath(_)));

    for path in ["../x", "a/../../x", "/etc/passwd", "a\\b", "", ".tmp-x/y"] {
        assert!(
            bad(store
                .write_explainer_files("exp1", 1, &[file(path, "x")])
                .map(drop)),
            "write {path:?}"
        );
        assert!(
            bad(store.read_explainer_file("exp1", 1, path).map(drop)),
            "read {path:?}"
        );
    }
    for id in ["..", "a/b", ".hidden", ""] {
        assert!(bad(store.delete_explainer(id)), "id {id:?}");
        assert!(bad(store.delete_attachment(id)), "att id {id:?}");
        assert!(bad(store.write_attachment(id, "f", b"x").map(drop)));
    }
    assert!(bad(store.write_attachment("att", "a/b", b"x").map(drop)));
    assert!(bad(store
        .write_explainer_files("exp1", 1, &[file("A.html", "1"), file("a.html", "2")])
        .map(drop)));
    assert!(bad(store
        .write_explainer_files("exp1", 1, &[file("a", "1"), file("a/b", "2")])
        .map(drop)));
    assert!(!tmp.path().join("x").exists());

    let many: Vec<_> = (0..=limits::FILES_PER_EXPLAINER)
        .map(|i| file(&format!("f{i}"), "x"))
        .collect();
    assert!(matches!(
        store.write_explainer_files("exp1", 1, &many),
        Err(ContentError::TooLarge(_))
    ));
    let huge = vec![0u8; limits::ATTACHMENT_BYTES as usize + 1];
    assert!(matches!(
        store.write_attachment("att", "big.bin", &huge),
        Err(ContentError::TooLarge(_))
    ));

    let full = BlobStore::open(tmp.path().join("store"))
        .unwrap()
        .with_keep_free(u64::MAX / 2);
    assert!(matches!(
        full.write_attachment("att", "small.txt", b"x"),
        Err(ContentError::StorageUnavailable(_))
    ));
    assert!(matches!(
        full.write_explainer_files("exp1", 1, &[file("index.html", "x")]),
        Err(ContentError::StorageUnavailable(_))
    ));
}

#[test]
fn list_explainer_files_uses_metadata_without_reading_full_payloads() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp);
    store
        .write_explainer_files("exp1", 1, &[file("index.html", "<p>hi</p>")])
        .unwrap();

    // A 128 MiB sparse file with mode 000 proves list_explainer_files neither opens nor hashes payloads.
    let big_path = tmp.path().join("store/explainers/exp1/v1/video.bin");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&big_path)
        .unwrap();
    f.set_len(limits::FILE_BYTES).unwrap();
    drop(f);
    std::fs::set_permissions(&big_path, std::fs::Permissions::from_mode(0o000)).unwrap();

    let listed = store.list_explainer_files("exp1", 1).unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].path, "index.html");
    assert_eq!(listed[1].path, "video.bin");
    assert_eq!(listed[1].byte_size, limits::FILE_BYTES);
    assert_eq!(listed[1].content_type, "application/octet-stream");
}

#[test]
fn prune_orphans_reclaims_unreferenced_attachments_and_temp_leftovers_bounded() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp);
    store.write_attachment("keep", "a.txt", b"keep").unwrap();
    store
        .write_attachment("inflight", "b.txt", b"busy")
        .unwrap();
    store.write_attachment("orphan1", "c.txt", b"gone").unwrap();
    store.write_attachment("orphan2", "d.txt", b"gone").unwrap();
    store
        .write_explainer_files("exp1", 1, &[file("index.html", "<p>ok</p>")])
        .unwrap();

    let root = tmp.path().join("store");
    std::fs::write(root.join("attachments/keep/.tmp-stale"), b"tmp").unwrap();
    std::fs::create_dir_all(root.join("explainers/exp1/.tmp-crash")).unwrap();
    std::fs::create_dir_all(root.join("explainers/exp1/.trash-old")).unwrap();

    let referenced = HashSet::from(["keep".to_string()]);
    let in_flight = HashSet::from(["inflight".to_string()]);

    let capped = store.prune_orphans(&referenced, &in_flight, 2).unwrap();
    assert!(capped.inspected <= 4, "two buckets, two entries each");

    let full = store.prune_orphans(&referenced, &in_flight, 64).unwrap();
    assert!(full.removed_attachments + capped.removed_attachments >= 2);
    assert!(!root.join("attachments/orphan1").exists());
    assert!(!root.join("attachments/orphan2").exists());
    assert!(!root.join("attachments/keep/.tmp-stale").exists());
    assert!(!root.join("explainers/exp1/.tmp-crash").exists());
    assert!(!root.join("explainers/exp1/.trash-old").exists());
    assert!(root.join("attachments/keep/a.txt").exists());
    assert!(root.join("attachments/inflight/b.txt").exists());
    assert!(root.join("explainers/exp1/v1/index.html").exists());
}

#[test]
fn trash_restore_and_purge_move_blobs_and_return_byte_identical() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp);
    let html = b"<h1>Hello</h1>\x00\xff";
    let asset = b"binary-asset-payload";
    let att_bytes = b"pdf-content";

    store
        .write_explainer_files(
            "exp1",
            1,
            &[
                ("index.html".to_string(), html.to_vec()),
                ("assets/data.bin".to_string(), asset.to_vec()),
            ],
        )
        .unwrap();
    store
        .write_attachment("att1", "notes.pdf", att_bytes)
        .unwrap();

    // Trash moves blobs out of active directories into trash/.
    store.trash_explainer("exp1").unwrap();
    store.trash_attachment("att1").unwrap();
    assert!(matches!(
        store.read_explainer_file("exp1", 1, "index.html"),
        Err(ContentError::NotFound(_))
    ));
    assert!(matches!(
        store.read_attachment("att1", "notes.pdf"),
        Err(ContentError::NotFound(_))
    ));
    assert!(tmp
        .path()
        .join("store/trash/explainers/exp1/v1/index.html")
        .exists());
    assert!(tmp
        .path()
        .join("store/trash/attachments/att1/notes.pdf")
        .exists());

    // Restore returns them byte-identical.
    store.restore_explainer("exp1").unwrap();
    store.restore_attachment("att1").unwrap();
    assert_eq!(
        store
            .read_explainer_file("exp1", 1, "index.html")
            .unwrap()
            .bytes,
        html
    );
    assert_eq!(
        store
            .read_explainer_file("exp1", 1, "assets/data.bin")
            .unwrap()
            .bytes,
        asset
    );
    assert_eq!(
        store.read_attachment("att1", "notes.pdf").unwrap().bytes,
        att_bytes
    );

    // Purge from trash removes files completely.
    store.trash_explainer("exp1").unwrap();
    store.trash_attachment("att1").unwrap();
    store.purge_explainer("exp1").unwrap();
    store.purge_attachment("att1").unwrap();
    assert!(!tmp.path().join("store/trash/explainers/exp1").exists());
    assert!(!tmp.path().join("store/trash/attachments/att1").exists());
}

#[test]
fn bounded_sweeps_converge_past_the_per_pass_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp);
    let root = tmp.path().join("store");
    let mut referenced = HashSet::new();
    for i in 0..300 {
        let id = format!("ref{i:03}");
        store.write_attachment(&id, "a.txt", id.as_bytes()).unwrap();
        referenced.insert(id);
    }
    for i in 0..40 {
        store
            .write_attachment(&format!("zorph{i:02}"), "a.txt", b"x")
            .unwrap();
    }
    store
        .write_explainer_files("exp1", 1, &[file("index.html", "<p>ok</p>")])
        .unwrap();
    std::fs::create_dir_all(root.join("explainers/exp1/.tmp-crash")).unwrap();

    let none = HashSet::new();
    for _ in 0..8 {
        let r = store.prune_orphans(&referenced, &none, 64).unwrap();
        assert!(r.inspected <= 128);
    }
    for i in 0..40 {
        assert!(
            !root.join(format!("attachments/zorph{i:02}")).exists(),
            "zorph{i:02}"
        );
    }
    assert!(!root.join("explainers/exp1/.tmp-crash").exists());
    for id in &referenced {
        assert!(root.join(format!("attachments/{id}/a.txt")).exists());
    }
    assert!(root.join("explainers/exp1/v1/index.html").exists());
}

#[test]
fn sweep_spares_staging_in_progress_even_through_another_handle() {
    let tmp = tempfile::tempdir().unwrap();
    let writer = std::sync::Arc::new(open(&tmp));
    let sweeper = open(&tmp); // fresh handle on the same root, as after a profile switch
    let root = tmp.path().join("store");
    let none = HashSet::new();
    let files: Vec<_> = (0..120)
        .map(|i| (format!("assets/f{i}.bin"), vec![7u8; 16 * 1024]))
        .collect();
    let w = writer.clone();
    let t = std::thread::spawn(move || {
        for v in 1..=15 {
            w.write_explainer_files("exp1", v, &files)
                .expect("write survives sweeps");
        }
    });
    while !t.is_finished() {
        sweeper.prune_orphans(&none, &none, 64).unwrap();
    }
    t.join().unwrap();
    // Crash leftovers are still reclaimed once nothing is writing.
    std::fs::create_dir_all(root.join("explainers/exp1/.tmp-crash")).unwrap();
    sweeper.prune_orphans(&none, &none, 64).unwrap();
    assert!(!root.join("explainers/exp1/.tmp-crash").exists());
}

#[test]
fn sweeps_converge_across_fresh_handles_past_the_app_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("store");
    let mut referenced = HashSet::new();
    for i in 0..600 {
        let id = format!("ref{i:03}");
        let dir = root.join(format!("attachments/{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), &id).unwrap();
        std::fs::write(dir.join("a.txt.vision.json"), "{}").unwrap();
        referenced.insert(id);
    }
    for i in 0..40 {
        let dir = root.join(format!("attachments/zorph{i:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
    }
    for i in 0..600 {
        let dir = root.join(format!("explainers/lesson{i:03}"));
        std::fs::create_dir_all(dir.join("v1")).unwrap();
        std::fs::write(dir.join("v1/index.html"), "<p>ok</p>").unwrap();
        std::fs::create_dir_all(dir.join(".tmp-crash")).unwrap();
    }

    let none = HashSet::new();
    // A new handle per pass is what a restart or `profiles_switch` produces.
    for _ in 0..4 {
        let store = open(&tmp);
        store.prune_orphans(&referenced, &none, 512).unwrap();
    }
    for i in 0..40 {
        assert!(!root.join(format!("attachments/zorph{i:02}")).exists());
    }
    for i in 0..600 {
        assert!(!root
            .join(format!("explainers/lesson{i:03}/.tmp-crash"))
            .exists());
        assert!(root
            .join(format!("explainers/lesson{i:03}/v1/index.html"))
            .exists());
    }
    for id in &referenced {
        assert!(root
            .join(format!("attachments/{id}/a.txt.vision.json"))
            .exists());
    }
}

#[test]
fn a_persisted_cursor_resumes_the_sweep_after_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("store");
    for id in ["a1", "b2", "c3"] {
        std::fs::create_dir_all(root.join(format!("attachments/{id}"))).unwrap();
    }
    std::fs::write(root.join(".sweep-cursor"), "b2\n\n").unwrap();
    let store = open(&tmp);
    store
        .prune_orphans(&HashSet::new(), &HashSet::new(), 1)
        .unwrap();
    assert!(!root.join("attachments/c3").exists());
    assert!(root.join("attachments/a1").exists() && root.join("attachments/b2").exists());
    assert_eq!(
        std::fs::read_to_string(root.join(".sweep-cursor")).unwrap(),
        "c3\n\n"
    );
}
