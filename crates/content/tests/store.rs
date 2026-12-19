use std::os::unix::fs::symlink;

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
        store.read_explainer_file("exp1", 1, "dir/secret.txt").map(drop)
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
    assert!(tmp.path().join("store/trash/explainers/exp1/v1/index.html").exists());
    assert!(tmp.path().join("store/trash/attachments/att1/notes.pdf").exists());

    // Restore returns them byte-identical.
    store.restore_explainer("exp1").unwrap();
    store.restore_attachment("att1").unwrap();
    assert_eq!(
        store.read_explainer_file("exp1", 1, "index.html").unwrap().bytes,
        html
    );
    assert_eq!(
        store.read_explainer_file("exp1", 1, "assets/data.bin").unwrap().bytes,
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
