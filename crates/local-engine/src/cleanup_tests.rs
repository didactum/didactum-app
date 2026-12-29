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
    let base = dir.path().join("local-engine");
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
        "logs/didactum-omlx.log", // the log from before the rename is kept on purpose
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
    let base = dir.path().join("local-engine");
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
    let base = dir.path().join("local-engine");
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

fn create_model(models_dir: &Path, relative: &str, weight_bytes: usize) -> u64 {
    let config = br#"{"model_type":"qwen3"}"#;
    let model_dir = models_dir.join(relative);
    fs::create_dir_all(&model_dir).unwrap();
    fs::write(model_dir.join("config.json"), config).unwrap();
    fs::write(model_dir.join("model.safetensors"), vec![7u8; weight_bytes]).unwrap();
    (config.len() + weight_bytes) as u64
}

#[test]
fn delete_single_flat_and_nested_models_prunes_only_empty_owner_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().join("models");
    let flat_bytes = create_model(&models, "FlatModel", 128);
    let nested_a = create_model(&models, "mlx-community/ModelA", 256);
    let nested_b = create_model(&models, "mlx-community/ModelB", 512);
    let solo_nested = create_model(&models, "solo-org/SoloModel", 64);

    // Delete flat model by case-insensitive id.
    let report = delete_local_model(&models, "flatmodel").unwrap();
    assert_eq!(
        report,
        ModelCleanupReport {
            removed_count: 1,
            reclaimed_bytes: flat_bytes,
        }
    );
    assert!(!models.join("FlatModel").exists());

    // Delete one of two sibling models under mlx-community: owner folder stays for ModelB.
    let report = delete_local_model(&models, "mlx-community/ModelA").unwrap();
    assert_eq!(
        report,
        ModelCleanupReport {
            removed_count: 1,
            reclaimed_bytes: nested_a,
        }
    );
    assert!(!models.join("mlx-community/ModelA").exists());
    assert!(models.join("mlx-community/ModelB").is_dir());

    // Delete the second sibling by leaf id: now mlx-community is empty and gets pruned.
    let report = delete_local_model(&models, "modelb").unwrap();
    assert_eq!(
        report,
        ModelCleanupReport {
            removed_count: 1,
            reclaimed_bytes: nested_b,
        }
    );
    assert!(!models.join("mlx-community").exists());

    // Delete solo nested model: empty parent solo-org is pruned.
    let report = delete_local_model(&models, "solo-org/SoloModel").unwrap();
    assert_eq!(
        report,
        ModelCleanupReport {
            removed_count: 1,
            reclaimed_bytes: solo_nested,
        }
    );
    assert!(!models.join("solo-org").exists());

    // Missing model returns NotFound.
    assert!(matches!(
        delete_local_model(&models, "solo-org/SoloModel"),
        Err(LocalEngineError::NotFound(_))
    ));
}

#[test]
fn delete_all_local_models_removes_models_empty_owners_and_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().join("models");
    let b1 = create_model(&models, "FlatOne", 100);
    let b2 = create_model(&models, "org-a/ModelOne", 200);
    let b3 = create_model(&models, "org-b/ModelTwo", 300);
    file(&models, ".downloads/org-c--partial/model.safetensors.part", 75);

    let report = delete_all_local_models(&models).unwrap();
    assert_eq!(
        report,
        ModelCleanupReport {
            removed_count: 3,
            reclaimed_bytes: b1 + b2 + b3 + 75,
        }
    );
    assert!(!models.join("FlatOne").exists());
    assert!(!models.join("org-a").exists());
    assert!(!models.join("org-b").exists());
    assert!(!models.join(".downloads").exists());

    // Repeating on empty dir is a clean no-op.
    assert_eq!(
        delete_all_local_models(&models).unwrap(),
        ModelCleanupReport::default()
    );
}

#[test]
fn delete_local_model_rejects_path_traversal_and_unsafe_ids() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().join("models");
    let outside = dir.path().join("outside-model");
    create_model(&models, "SafeModel", 64);
    create_model(dir.path(), "outside-model", 64);

    for bad in [
        "",
        "   ",
        "..",
        "../outside-model",
        "org/../../outside-model",
        "/etc/passwd",
        ".downloads",
        "org/.hidden",
        "a/b/c",
        "org\\model",
    ] {
        let err = delete_local_model(&models, bad).unwrap_err();
        assert!(
            matches!(err, LocalEngineError::InvalidInput(_)),
            "expected InvalidInput for '{bad}', got {err:?}"
        );
    }
    assert!(outside.join("model.safetensors").is_file());
    assert!(models.join("SafeModel/model.safetensors").is_file());
}

#[test]
fn delete_local_model_unlinks_symlinks_without_touching_outside_targets() {
    let dir = tempfile::tempdir().unwrap();
    let outside_model = dir.path().join("outside-model");
    let outside_org = dir.path().join("outside-org");
    let models = dir.path().join("models");
    fs::create_dir_all(&models).unwrap();

    create_model(dir.path(), "outside-model", 100);
    create_model(&outside_org, "RealInsideOutsideOrg", 100);

    // 1. Direct symlinked model entry inside models_dir.
    symlink(&outside_model, models.join("LinkedModel")).unwrap();
    let report = delete_local_model(&models, "LinkedModel").unwrap();
    assert_eq!(
        report,
        ModelCleanupReport {
            removed_count: 1,
            reclaimed_bytes: 0,
        }
    );
    assert!(fs::symlink_metadata(models.join("LinkedModel")).is_err());
    assert!(outside_model.join("model.safetensors").is_file());

    // 2. Symlinked owner folder pointing outside models_dir must never be traversed.
    symlink(&outside_org, models.join("linked-org")).unwrap();
    let err = delete_local_model(&models, "linked-org/RealInsideOutsideOrg").unwrap_err();
    assert!(matches!(err, LocalEngineError::NotFound(_)), "{err:?}");
    assert!(outside_org
        .join("RealInsideOutsideOrg/model.safetensors")
        .is_file());

    // 3. delete_all_local_models also skips models under symlinked owner folders.
    let report = delete_all_local_models(&models).unwrap();
    assert_eq!(report, ModelCleanupReport::default());
    assert!(outside_org
        .join("RealInsideOutsideOrg/model.safetensors")
        .is_file());

    // 4. Symlinked models_dir itself is never followed.
    let linked_root = dir.path().join("linked-models-root");
    symlink(&outside_org, &linked_root).unwrap();
    assert!(matches!(
        delete_local_model(&linked_root, "RealInsideOutsideOrg"),
        Err(LocalEngineError::NotFound(_))
    ));
    assert_eq!(
        delete_all_local_models(&linked_root).unwrap(),
        ModelCleanupReport::default()
    );
    assert!(outside_org
        .join("RealInsideOutsideOrg/model.safetensors")
        .is_file());
}

#[test]
fn a_linked_owner_never_shadows_or_blurs_a_real_model() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().join("models");
    let outside = dir.path().join("outside-org");
    create_model(&outside, "Foo", 100);
    let bytes = create_model(&models, "mlx-community/Foo", 200);
    // Sorts first, and holds a model of the same name.
    symlink(&outside, models.join("aaa-linked-org")).unwrap();

    let report = delete_local_model(&models, "Foo").unwrap();

    assert_eq!(report, ModelCleanupReport { removed_count: 1, reclaimed_bytes: bytes });
    assert!(!models.join("mlx-community").exists());
    assert!(outside.join("Foo/model.safetensors").is_file());
}

#[test]
fn a_bare_name_two_owners_share_is_refused_and_the_full_id_picks_one() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().join("models");
    create_model(&models, "org-a/Foo", 100);
    create_model(&models, "org-b/Foo", 100);

    let error = delete_local_model(&models, "foo").unwrap_err();
    assert!(matches!(&error, LocalEngineError::Conflict(why) if why.contains("org-b/Foo")), "{error:?}");
    assert!(models.join("org-a/Foo").is_dir() && models.join("org-b/Foo").is_dir());

    delete_local_model(&models, "org-b/Foo").unwrap();
    assert!(models.join("org-a/Foo").is_dir() && !models.join("org-b").exists());

    // A folder of exactly that name is not ambiguous.
    create_model(&models, "Foo", 100);
    delete_local_model(&models, "Foo").unwrap();
    assert!(models.join("org-a/Foo").is_dir() && !models.join("Foo").exists());
}

#[test]
fn ids_match_across_a_missing_owner_but_never_across_two_owners() {
    for (a, b) in [("Foo", "foo"), ("org/Foo", "ORG/foo"), ("org/Foo", "Foo"), ("foo", "org/Foo")] {
        assert!(model_ids_match(a, b), "{a} ~ {b}");
    }
    for (a, b) in [
        ("org-a/Foo", "org-b/Foo"),
        ("../Foo", "Foo"),
        ("../Foo", "../Foo"),
        ("org/../Foo", "Foo"),
        ("/Foo", "Foo"),
        ("Foo/", "Foo"),
        ("", ""),
        ("a/b/Foo", "Foo"),
    ] {
        assert!(!model_ids_match(a, b), "{a} !~ {b}");
        assert!(!model_ids_match(b, a), "{b} !~ {a}");
    }
}
