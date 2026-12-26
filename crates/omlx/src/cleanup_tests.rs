use std::os::unix::fs::symlink;
use std::path::Path;

use super::*;

fn file(root: &Path, path: &str, bytes: usize) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![0; bytes]).unwrap();
}

#[test]
fn legacy_installs_go_and_everything_else_stays_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("omlx");
    let legacy = [
        "oMLX.app/Contents/MacOS/omlx-cli",
        ".oMLX.app.new-0a1b2c3d/x",
        ".oMLX.app.old-0a1b2c3d/x",
        ".oMLX.app.new/x",
        "venv/bin/omlx",
        "downloads/oMLX-0.8.5.dmg",
        "cache/oxil/blocks",
        "cache/kv_slab_index.sqlite",
        "cache/a/dead.safetensors",
        "bin/oxil-server",
        "bin/oxil",
        "bin/oxil-bench",
        "bin/.oxil-tmp",
    ];
    let kept = [
        "models/org/model/model.safetensors",
        "panel/panel.json",
        "bin/dade-server",
        "bin/dade",
        "bin/oxil-notes.txt",
        "logs/didactum-omlx.log",
        "settings.json",
        "venv-mine/notes",
        "notes.txt",
    ];
    for path in legacy.iter().chain(&kept) {
        file(&base, path, 10);
    }
    file(dir.path(), "oMLX.app/outside", 10);

    let report = reclaim_legacy_engines(&base);

    assert_eq!(
        report,
        LegacyCleanupReport {
            removed_entries: 11,
            reclaimed_bytes: 10 * legacy.len() as u64,
        }
    );
    for path in legacy {
        assert!(!base.join(path).exists(), "{path}");
    }
    for path in kept {
        assert_eq!(fs::read(base.join(path)).unwrap().len(), 10, "{path}");
    }
    assert!(dir.path().join("oMLX.app/outside").is_file());
    assert_eq!(
        reclaim_legacy_engines(&base),
        LegacyCleanupReport::default()
    );
}

#[test]
fn a_link_is_removed_and_what_it_points_at_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    let base = dir.path().join("omlx");
    file(&outside, "keep", 10);
    file(&outside, "oxil", 10);
    fs::create_dir_all(base.join("downloads")).unwrap();
    for link in ["venv", "cache", "downloads/inside"] {
        symlink(&outside, base.join(link)).unwrap();
    }
    // A linked `bin` is not searched: its entries are outside the engine folder.
    symlink(&outside, base.join("bin")).unwrap();

    let report = reclaim_legacy_engines(&base);

    assert_eq!(
        report,
        LegacyCleanupReport {
            removed_entries: 3,
            reclaimed_bytes: 0,
        }
    );
    for gone in ["venv", "cache", "downloads"] {
        assert!(fs::symlink_metadata(base.join(gone)).is_err(), "{gone}");
    }
    assert!(outside.join("keep").is_file() && outside.join("oxil").is_file());
}

#[test]
fn a_folder_that_is_not_there_is_nothing_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let report = reclaim_legacy_engines(&dir.path().join("missing"));
    assert_eq!(report, LegacyCleanupReport::default());
}

#[test]
fn a_linked_engine_folder_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    let base = dir.path().join("omlx");
    for path in ["venv/bin/omlx", "cache/oxil/slab", "bin/oxil"] {
        file(&outside, path, 10);
    }
    symlink(&outside, &base).unwrap();

    let report = reclaim_legacy_engines(&base);

    assert_eq!(report, LegacyCleanupReport::default());
    for path in ["venv/bin/omlx", "cache/oxil/slab", "bin/oxil"] {
        assert!(outside.join(path).is_file(), "{path}");
    }
}
