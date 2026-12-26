use std::path::Path;

use omlx::engine::LocalEngine;
use omlx::{
    classify_hardware, import_local_model_dir, model_catalog, model_catalog_for_engine,
    model_catalog_with_pressure, model_family, model_short_name, DadeEngine, OmlxError,
};

const GIB: u64 = 1 << 30;

#[test]
fn every_ram_bracket_recommends_exactly_one_model() {
    let empty = tempfile::tempdir().unwrap();
    for (ram, expected) in [
        (8, vec!["mlx-community/Qwen3.5-4B-MLX-4bit"]),
        (16, vec!["lmstudio-community/gemma-4-12B-it-MLX-4bit"]),
        (18, vec!["lmstudio-community/gemma-4-12B-it-MLX-4bit"]),
        (24, vec!["mlx-community/Inkling-2-Mini-oQ4e-mtp"]),
        (32, vec!["mlx-community/Inkling-2-Mini-oQ4e-mtp"]),
        (36, vec!["lmstudio-community/Inkling-2-Mini-MLX-6bit"]),
        (48, vec!["mlx-community/Qwen4-35B-A3B-oQ4e-mtp"]),
        (64, vec!["mlx-community/Qwen4-35B-A3B-oQ4e-mtp"]),
        (128, vec!["mlx-community/Qwen4-35B-A3B-oQ4e-mtp"]),
    ] {
        let hw = classify_hardware("arm64", "26.1", ram * GIB, Some(0), 500 * GIB);
        let catalog = model_catalog(&hw, empty.path());
        assert_eq!(catalog.len(), 9, "catalog must expose all 9 models");
        let recommended: Vec<String> = catalog
            .iter()
            .filter(|m| m.recommended_for_host)
            .map(|m| m.repo_id.clone())
            .collect();
        assert_eq!(recommended, expected, "{ram} GB");
        // The names and memory verdict both pickers render.
        for m in &catalog {
            assert_eq!(m.short_name, model_short_name(&m.id));
            assert!(m.display_name.starts_with(&m.family_label), "{}", m.id);
            let short = u64::from(m.min_ram_gb) > ram;
            assert_eq!(m.short_of_ram, short, "{} on {ram} GB", m.id);
        }
        assert_eq!(
            hw.recommended_ram_budget_gb,
            (ram as f64 * 6.5).round() / 10.0
        );
        let qwen4b = catalog
            .iter()
            .find(|m| m.repo_id == "mlx-community/Qwen3.5-4B-MLX-4bit")
            .expect("Qwen 3.5 4B must be in catalog");
        assert_eq!(qwen4b.family, "qwen");
        assert_eq!(qwen4b.size_gb, 3.06);
        assert_eq!(qwen4b.min_ram_gb, 8);
        assert!(qwen4b.supports_vision);
        assert_eq!(qwen4b.recommended_for_host, ram < 16);

        let gemma4 = catalog
            .iter()
            .find(|m| m.repo_id == "lmstudio-community/gemma-4-12B-it-MLX-4bit")
            .expect("Gemma 4 12B must be in catalog");
        assert_eq!(gemma4.family, "gemma4");
        assert_eq!(gemma4.size_gb, 6.77);
        assert_eq!(gemma4.min_ram_gb, 16);
        assert!(gemma4.supports_vision);
        assert_eq!(gemma4.recommended_for_host, (16..24).contains(&ram));

        let qwen35 = catalog
            .iter()
            .find(|m| m.repo_id == "mlx-community/Qwen3.5-9B-MLX-4bit")
            .expect("Qwen 3.5 9B must be in catalog");
        assert_eq!(qwen35.family, "qwen");
        assert_eq!(qwen35.size_gb, 5.98);
        assert_eq!(qwen35.min_ram_gb, 16);
        assert!(qwen35.supports_vision);
        assert!(!qwen35.recommended_for_host);

        let qwen4 = catalog
            .iter()
            .find(|m| m.repo_id == "mlx-community/Qwen4-35B-A3B-oQ4e-mtp")
            .expect("Qwen4 must be in catalog");
        assert_eq!(qwen4.family, "qwen4");
        assert_eq!(qwen4.size_gb, 35.2);
        assert_eq!(qwen4.min_ram_gb, 48);
        assert_eq!(qwen4.recommended_for_host, ram >= 48);
    }

    // A wired limit below the share caps the budget.
    let capped = classify_hardware("arm64", "26.1", 64 * GIB, Some(20 * 1024), 0);
    assert_eq!(capped.recommended_ram_budget_gb, 20.0);
    // Nothing is recommended where oMLX cannot run.
    let intel = classify_hardware("x86_64", "15.2", 64 * GIB, None, 0);
    assert!(model_catalog(&intel, empty.path())
        .iter()
        .all(|m| !m.recommended_for_host));
}

#[test]
fn compact_host_under_swap_pressure_recommends_ultra_compact_and_warns_before_download() {
    let empty = tempfile::tempdir().unwrap();
    let hw16 = classify_hardware("arm64", "27.0", 16 * GIB, Some(0), 90 * GIB);
    let constrained = model_catalog_with_pressure(&hw16, empty.path(), Some(3802), Some("normal"));
    let qwen4b = constrained
        .iter()
        .find(|m| m.repo_id == "mlx-community/Qwen3.5-4B-MLX-4bit")
        .unwrap();
    let gemma4 = constrained
        .iter()
        .find(|m| m.repo_id == "lmstudio-community/gemma-4-12B-it-MLX-4bit")
        .unwrap();
    let qwen9b = constrained
        .iter()
        .find(|m| m.repo_id == "mlx-community/Qwen3.5-9B-MLX-4bit")
        .unwrap();
    assert!(qwen4b.recommended_for_host);
    assert!(!gemma4.recommended_for_host);
    assert!(
        gemma4.fit_label.contains("3.7 GB swap in use")
            && gemma4.fit_label.contains("Qwen 3.5 4B"),
        "got: {}",
        gemma4.fit_label
    );
    assert!(
        qwen9b.fit_label.contains("3.7 GB swap in use")
            && qwen9b.fit_label.contains("Qwen 3.5 4B"),
        "got: {}",
        qwen9b.fit_label
    );
}

#[test]
fn model_identity_helpers_and_local_qwen4_detection() {
    assert_eq!(model_family("lmstudio-community/gemma-4-12B-it-MLX-4bit"), "gemma4");
    assert_eq!(model_family("gemma4_unified"), "gemma4");
    assert_eq!(model_family("mlx-community/Qwen3.5-9B-MLX-4bit"), "qwen");
    assert_eq!(model_family("mlx-community/Qwen4-35B-A3B-oQ4e-mtp"), "qwen4");
    assert_eq!(model_family("Qwen4-35B-A3B-oQ4e-mtp"), "qwen4");
    assert_eq!(model_family("mlx-community/Inkling-2-Mini-oQ4e-mtp"), "inkling");
    assert_eq!(model_family("my-org/Llama-3.2-8B-4bit"), "llama");
    assert_eq!(model_family("mlx-community/gemma-3-4b-it-4bit"), "gemma3");

    assert_eq!(model_short_name("lmstudio-community/gemma-4-12B-it-MLX-4bit"), "Gemma 4");
    assert_eq!(model_short_name("gemma-4-12B-it-MLX-4bit"), "Gemma 4");
    assert_eq!(model_short_name("mlx-community/Qwen3.5-9B-MLX-4bit"), "Qwen 3.5");
    assert_eq!(model_short_name("Qwen3_5-9B"), "Qwen 3.5");
    assert_eq!(model_short_name("Qwen-2.5-7B"), "Qwen");
    assert_eq!(model_short_name("Qwen4-35B-A3B-oQ4e-mtp"), "Qwen4");
    assert_eq!(model_short_name("mlx-community/Qwen4-35B-A3B-oQ4e-mtp"), "Qwen4");
    assert_eq!(model_short_name("Inkling-2-Mini-oQ4e-mtp"), "Inkling");
    assert_eq!(model_short_name("my-org/Llama-3.2-8B-4bit"), "Llama-3.2-8B-4bit");
    // Every spelling of a family reads the same.
    assert_eq!(model_short_name("Qwen3-5-9B"), "Qwen 3.5");
    assert_eq!(model_short_name("Qwen-3_5-9B"), "Qwen 3.5");
    assert_eq!(model_short_name("qwen-3.5-9b"), "Qwen 3.5");
    assert_eq!(model_short_name("Qwen35-9B"), "Qwen 3.5");
    assert_eq!(model_short_name("Gemma4-12B"), "Gemma 4");
    assert_eq!(model_short_name("GEMMA-4-12B"), "Gemma 4");
    assert_eq!(model_short_name("qwen-4B"), "Qwen4");
    assert_eq!(model_short_name("Qwen-2.5-7B"), "Qwen");
    assert_eq!(model_short_name("gemma-3-4b"), "gemma-3-4b");

    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");
    let custom_qwen = models.join("Custom-Qwen4-9B");
    write_model(&custom_qwen, &BOTH);
    let custom_gemma = models.join("Custom-Gemma-4-12B");
    write_model(&custom_gemma, &BOTH);
    let hw = classify_hardware("arm64", "26.1", 64 * GIB, None, 500 * GIB);
    let catalog = model_catalog(&hw, &models);
    let item = catalog.iter().find(|m| m.id == "Custom-Qwen4-9B").unwrap();
    assert_eq!(item.family, "qwen4");
    let gemma_item = catalog.iter().find(|m| m.id == "Custom-Gemma-4-12B").unwrap();
    assert_eq!(gemma_item.family, "gemma4");
}

fn write_model(dir: &Path, shards: &[&str]) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("config.json"), r#"{"model_type":"inkling2_loop"}"#).unwrap();
    let map = r#"{"weight_map":{"a":"model-00001-of-00002.safetensors","b":"model-00002-of-00002.safetensors"}}"#;
    std::fs::write(dir.join("model.safetensors.index.json"), map).unwrap();
    for shard in shards {
        std::fs::write(dir.join(shard), b"weights").unwrap();
    }
}

const BOTH: [&str; 2] = [
    "model-00001-of-00002.safetensors",
    "model-00002-of-00002.safetensors",
];

#[test]
fn local_folders_are_validated_imported_and_marked_installed() {
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");
    let hw = classify_hardware("arm64", "26.1", 24 * GIB, None, 500 * GIB);

    // A half-downloaded folder is neither importable nor "installed".
    let partial = root.path().join("partial");
    write_model(&partial, &BOTH[..1]);
    assert!(matches!(
        import_local_model_dir(&partial, &models),
        Err(OmlxError::InvalidInput(_))
    ));
    write_model(
        &models.join("mlx-community/Inkling-2-Mini-oQ4e-mtp"),
        &BOTH[..1],
    );
    assert!(!model_catalog(&hw, &models).iter().any(|m| m.installed));

    write_model(&models.join("mlx-community/Inkling-2-Mini-oQ4e-mtp"), &BOTH);
    let source = root.path().join("My-Finetune");
    write_model(&source, &BOTH);
    assert_eq!(
        import_local_model_dir(&source, &models).unwrap().id,
        "My-Finetune"
    );
    // The import is independent of the source.
    std::fs::remove_dir_all(&source).unwrap();

    let installed: Vec<String> = model_catalog(&hw, &models)
        .into_iter()
        .filter(|m| m.installed)
        .map(|m| m.id)
        .collect();
    assert_eq!(installed, ["Inkling-2-Mini-oQ4e-mtp", "My-Finetune"]);

    // A second import never overwrites an installed model.
    write_model(&source, &BOTH);
    assert!(matches!(
        import_local_model_dir(&source, &models),
        Err(OmlxError::Conflict(_))
    ));
}

#[test]
fn a_dade_only_mac_is_always_recommended_one_model_dade_can_run() {
    let empty = tempfile::tempdir().unwrap();
    for (ram, expected) in [
        (8, "mlx-community/Qwen3.5-4B-MLX-4bit"),
        (16, "mlx-community/Qwen3.5-9B-MLX-4bit"),
        (24, "mlx-community/Qwen3.5-9B-MLX-4bit"),
        (36, "mlx-community/Qwen3.5-9B-MLX-4bit"),
        (48, "mlx-community/Qwen4-35B-A3B-oQ4e-mtp"),
        (64, "mlx-community/Qwen4-35B-A3B-oQ4e-mtp"),
    ] {
        let hw = classify_hardware("arm64", "26.1", ram * GIB, Some(0), 500 * GIB);
        let catalog = model_catalog_for_engine(&hw, empty.path(), None, None, true);
        let recommended: Vec<_> = catalog.iter().filter(|m| m.recommended_for_host).collect();
        assert_eq!(recommended.len(), 1, "{ram} GB");
        assert_eq!(recommended[0].repo_id, expected, "{ram} GB");
        assert_eq!(recommended[0].fit_label, "Recommended for your Mac");
        assert!(DadeEngine.supports_model(&recommended[0].id, None));
        for m in &catalog {
            let runs = DadeEngine.supports_model(&m.repo_id, None);
            assert_eq!(m.fit_label == "Requires oMLX", !runs, "{} {ram} GB", m.id);
        }
    }
}

#[test]
fn an_installed_model_dade_cannot_run_is_not_recommended_there() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().join("models");
    let gemma = models.join("gemma-4-12B-it-MLX-4bit");
    std::fs::create_dir_all(&gemma).unwrap();
    std::fs::write(gemma.join("config.json"), r#"{"model_type":"gemma4"}"#).unwrap();
    std::fs::write(gemma.join("model.safetensors"), b"stub").unwrap();
    let hw = classify_hardware("arm64", "26.1", 16 * GIB, Some(0), 500 * GIB);

    for (swap, expected) in [(None, "Qwen3.5-9B"), (Some(3802), "Qwen3.5-4B")] {
        let catalog = model_catalog_for_engine(&hw, &models, swap, None, true);
        let recommended: Vec<_> = catalog.iter().filter(|m| m.recommended_for_host).collect();
        assert_eq!(recommended.len(), 1, "{swap:?}");
        assert!(recommended[0].id.starts_with(expected), "{}", recommended[0].id);
        assert!(catalog.iter().any(|m| m.installed && m.fit_label != "Requires oMLX"));
    }
}
