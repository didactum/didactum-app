use std::path::Path;

use local_engine::catalog::{CATALOG, MISTRAL_FITQ_REPO_ID};
use local_engine::engine::LocalEngine;
use local_engine::hardware::GpuProfile;
use local_engine::{
    classify_hardware, import_local_model_dir, model_catalog, model_catalog_with_pressure,
    model_family, model_short_name, Advice, DadeEngine, LocalEngineError, Pace, DUAL_MODEL_TIERS,
};
use protocol::{HardwareProfile, ModelCatalogItem, ModelFit, ModelTier};

const GIB: u64 = 1 << 30;

#[test]
fn every_ram_bracket_recommends_exactly_one_model() {
    let empty = tempfile::tempdir().unwrap();
    for (ram, expected) in [
        (8, vec!["mlx-community/Qwen3.5-4B-MLX-4bit"]),
        (16, vec!["mlx-community/Qwen3.5-9B-MLX-4bit"]),
        (18, vec!["mlx-community/Qwen3.5-9B-MLX-4bit"]),
        (24, vec!["mlx-community/Qwen3.5-9B-MLX-4bit"]),
        (32, vec!["mlx-community/gemma-4-26b-a4b-it-4bit"]),
        (36, vec!["mlx-community/Muse-Glimmer-1.5-30B-MLX-4bit"]),
        (48, vec!["mlx-community/Qwen4-35B-A3B-oQ4e-mtp"]),
        (64, vec![MISTRAL_FITQ_REPO_ID]),
        (128, vec![MISTRAL_FITQ_REPO_ID]),
    ] {
        let hw = classify_hardware("arm64", "26.1", ram * GIB, Some(0), 500 * GIB);
        let catalog = model_catalog(&hw, empty.path());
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

        let qwen35 = catalog
            .iter()
            .find(|m| m.repo_id == "mlx-community/Qwen3.5-9B-MLX-4bit")
            .expect("Qwen 3.5 9B must be in catalog");
        assert_eq!(qwen35.family, "qwen");
        assert_eq!(qwen35.size_gb, 5.98);
        assert_eq!(qwen35.min_ram_gb, 16);
        assert!(qwen35.supports_vision);
        assert_eq!(qwen35.recommended_for_host, (16..32).contains(&ram));

        let qwen4 = catalog
            .iter()
            .find(|m| m.repo_id == "mlx-community/Qwen4-35B-A3B-oQ4e-mtp")
            .expect("Qwen4 must be in catalog");
        assert_eq!(qwen4.family, "qwen4");
        assert_eq!(qwen4.size_gb, 35.22);
        assert_eq!(qwen4.min_ram_gb, 48);
        assert_eq!(qwen4.recommended_for_host, (48..64).contains(&ram));
    }

    // A wired limit below the share caps the budget.
    let capped = classify_hardware("arm64", "26.1", 64 * GIB, Some(20 * 1024), 0);
    assert_eq!(capped.recommended_ram_budget_gb, 20.0);
    // Nothing is recommended where the engine cannot run.
    let intel = classify_hardware("x86_64", "15.2", 64 * GIB, None, 0);
    assert!(model_catalog(&intel, empty.path())
        .iter()
        .all(|m| !m.recommended_for_host));
}

#[test]
fn compact_host_under_swap_pressure_recommends_the_light_model_and_warns_before_download() {
    let empty = tempfile::tempdir().unwrap();
    let hw16 = classify_hardware("arm64", "27.0", 16 * GIB, Some(0), 90 * GIB);
    let constrained = model_catalog_with_pressure(&hw16, empty.path(), Some(3802), Some("normal"), &Pace::default());
    let qwen4b = constrained
        .iter()
        .find(|m| m.repo_id == "mlx-community/Qwen3.5-4B-MLX-4bit")
        .unwrap();
    let qwen9b = constrained
        .iter()
        .find(|m| m.repo_id == "mlx-community/Qwen3.5-9B-MLX-4bit")
        .unwrap();
    assert!(qwen4b.recommended_for_host);
    assert!(!qwen9b.recommended_for_host);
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
    assert_eq!(model_family("mlx-community/Mistral-7B-Instruct-v0.3-4bit"), "mistral");
    assert_eq!(model_family("mlx-community/Muse-Glimmer-1.5-30B-MLX-4bit"), "muse_glimmer");
    assert_eq!(model_short_name("mistralai/NemoChonk-Nano-95B-A7B-Preview"), "Mistral 5");

    assert_eq!(model_short_name("lmstudio-community/gemma-4-12B-it-MLX-4bit"), "Gemma 4");
    assert_eq!(model_short_name("gemma-4-12B-it-MLX-4bit"), "Gemma 4");
    assert_eq!(model_short_name("mlx-community/Qwen3.5-9B-MLX-4bit"), "Qwen 3.5");
    assert_eq!(model_short_name("Qwen3_5-9B"), "Qwen 3.5");
    assert_eq!(model_short_name("Qwen-2.5-7B"), "Qwen");
    assert_eq!(model_short_name("Qwen4-35B-A3B-oQ4e-mtp"), "Qwen 4");
    assert_eq!(model_short_name("mlx-community/Qwen4-35B-A3B-oQ4e-mtp"), "Qwen 4");
    assert_eq!(model_short_name("Inkling-2-Mini-oQ4e-mtp"), "Inkling");
    assert_eq!(model_short_name("my-org/Llama-3.2-8B-4bit"), "Llama");
    // Every spelling of a family reads the same.
    assert_eq!(model_short_name("Qwen3-5-9B"), "Qwen 3.5");
    assert_eq!(model_short_name("Qwen-3_5-9B"), "Qwen 3.5");
    assert_eq!(model_short_name("qwen-3.5-9b"), "Qwen 3.5");
    assert_eq!(model_short_name("Qwen35-9B"), "Qwen 3.5");
    assert_eq!(model_short_name("Gemma4-12B"), "Gemma 4");
    assert_eq!(model_short_name("GEMMA-4-12B"), "Gemma 4");
    assert_eq!(model_short_name("qwen-4B"), "Qwen 4");
    assert_eq!(model_short_name("Qwen-2.5-7B"), "Qwen");
    assert_eq!(model_short_name("gemma-3-4b"), "Gemma 3");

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
    assert_eq!(item.display_name, "Custom Qwen 4 · 9B");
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
        Err(LocalEngineError::InvalidInput(_))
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
        Err(LocalEngineError::Conflict(_))
    ));
}

#[test]
fn the_engine_runs_all_but_four_catalog_models_and_lists_the_panel_members() {
    let empty = tempfile::tempdir().unwrap();
    let catalog = model_catalog(&mac(64), empty.path());
    for m in &catalog {
        let runs = DadeEngine.supports_model(&m.repo_id, None);
        let refused = ["Gemma 4 · E4B", "Gemma 4 · E2B", "Gemma 4 · 31B", "Qwen 3.5 · 35B"];
        assert_eq!(runs, !refused.contains(&&*m.display_name), "{}", m.repo_id);
    }
    for tier in DUAL_MODEL_TIERS {
        for member in [tier.lead, tier.verifier] {
            // Llama still checks on an 8 GB Mac that has it, and is not offered to new learners.
            let listed = catalog.iter().any(|m| m.repo_id == member);
            assert_eq!(listed, !member.contains("Llama"), "{member}");
        }
    }
}

fn mac(ram: u64) -> HardwareProfile {
    classify_hardware("arm64", "26.1", ram * GIB, Some(0), 500 * GIB)
}

/// Fast, Balanced, Smart and Genius as this catalog resolves them, by display name.
fn picks(catalog: &[ModelCatalogItem]) -> [Option<&str>; 4] {
    ModelTier::ALL.map(|tier| {
        let mut names = catalog.iter().filter(|m| m.tier_picks.contains(&tier));
        let first = names.next().map(|m| &*m.display_name);
        assert!(names.next().is_none(), "{tier:?} has one pick");
        first
    })
}

/// Tier, order and memory floor decide what is recommended and what is paid for, and a brand's
/// server has the same table: a change on one side alone gives two answers.
#[test]
fn every_model_keeps_the_tier_order_and_floor_the_server_has() {
    let table: Vec<_> = CATALOG.iter().map(|e| (e.tier, e.display_name, e.min_ram_gb)).collect();
    use ModelTier::{Balanced, Fast, Genius, Smart};
    let want = [
        (Fast, "Inkling 2 · Mini", 16),
        (Fast, "Inkling 2 · Mini Plus", 32),
        (Fast, "Gemma 4 · E4B", 16),
        (Fast, "Qwen 3.5 · 4B", 8),
        (Fast, "Gemma 3 · 4B", 8),
        (Fast, "Mistral · 7B", 8),
        (Fast, "Gemma 4 · E2B", 8),
        (Fast, "Qwen 3.5 · 2B", 8),
        (Fast, "Gemma 3 · 1B", 8),
        (Fast, "Qwen 3.5 · 0.8B", 8),
        (Balanced, "Gemma 4 · 26B", 32),
        (Balanced, "Qwen 3.5 · 27B", 32),
        (Balanced, "Qwen 3.5 · 9B", 16),
        (Balanced, "Gemma 3 · 12B", 16),
        (Balanced, "Mistral Small · 24B", 24),
        (Smart, "Qwen 4 · 35B", 48),
        (Smart, "Muse Glimmer 1.5 · 30B", 36),
        (Smart, "Qwen 3.5 · 35B", 36),
        (Smart, "Gemma 4 · 31B", 32),
        // No build of it fits a Mac.
        (Genius, "DeepSeek V4.1 · Flash", 768),
        (Genius, "Mistral 5 · 95B", 64),
        (Genius, "Mistral 5 · 95B Preview", 128),
    ];
    assert_eq!(table, want);
}

#[test]
fn every_mac_resolves_the_four_tiers() {
    let empty = tempfile::tempdir().unwrap();
    let (qwen4b, inkling) = (Some("Qwen 3.5 · 4B"), Some("Inkling 2 · Mini"));
    let (qwen9b, gemma26) = (Some("Qwen 3.5 · 9B"), Some("Gemma 4 · 26B"));
    let (glimmer, qwen4) = (Some("Muse Glimmer 1.5 · 30B"), Some("Qwen 4 · 35B"));
    let mistral5 = Some("Mistral 5 · 95B");
    for (ram, want, recommended) in [
        (8, [qwen4b, None, None, None], qwen4b),
        (16, [qwen4b, qwen9b, None, None], qwen9b),
        (24, [inkling, qwen9b, None, None], qwen9b),
        (32, [inkling, gemma26, None, None], gemma26),
        (36, [inkling, gemma26, glimmer, None], glimmer),
        (48, [inkling, gemma26, qwen4, None], qwen4),
        (64, [inkling, gemma26, qwen4, mistral5], mistral5),
        (128, [inkling, gemma26, qwen4, mistral5], mistral5),
    ] {
        let catalog = model_catalog(&mac(ram), empty.path());
        assert_eq!(picks(&catalog), want, "{ram} GB");
        let named = catalog.iter().find(|m| m.recommended_for_host);
        assert_eq!(named.map(|m| &*m.display_name), recommended, "{ram} GB");
    }
}

/// What a Mac with this chip is told to start with, and its smartest, by display name.
fn advised(chip: &str, gpu_cores: u64, ram: u64, advice: Option<Advice>) -> [Option<(String, f64)>; 2] {
    let empty = tempfile::tempdir().unwrap();
    let gpu = GpuProfile { chip: chip.into(), gpu_cores: Some(gpu_cores), probed_gb_s: None };
    let catalog = model_catalog_with_pressure(&mac(ram), empty.path(), None, None, &Pace { gpu, advice, ..Pace::default() });
    let named = |wanted: fn(&ModelCatalogItem) -> bool| {
        let mut marked = catalog.iter().filter(|m| wanted(m));
        let first = marked.next().map(|m| (m.display_name.clone(), m.decode_tok_s.unwrap()));
        assert!(marked.next().is_none());
        first
    };
    [named(|m| m.recommended_for_host), named(|m| m.deepest_for_host)]
}

#[test]
fn a_mac_starts_with_the_smartest_model_that_keeps_up() {
    let (inkling, gemma26, qwen4, mistral5) = ("Inkling 2 · Mini", "Gemma 4 · 26B", "Qwen 4 · 35B", "Mistral 5 · 95B");
    for (chip, cores, ram, first, at_least, deepest) in [
        // Past 100 tokens a second.
        ("Apple M4 Max", 40, 64, mistral5, 100.0, mistral5),
        ("Apple M5 Pro", 20, 64, qwen4, 100.0, mistral5),
        ("Apple M5 Max", 40, 128, mistral5, 100.0, mistral5),
        ("Apple M4 Max", 32, 36, gemma26, 100.0, "Muse Glimmer 1.5 · 30B"),
        ("Apple M4 Pro", 20, 24, inkling, 100.0, "Qwen 3.5 · 9B"),
        ("Apple M5 Pro", 20, 24, inkling, 100.0, "Qwen 3.5 · 9B"),
        ("Apple M4 Pro", 20, 32, inkling, 100.0, gemma26),
        ("Apple M5 Pro", 20, 32, gemma26, 100.0, gemma26),
        ("Apple M5 Pro", 20, 36, gemma26, 100.0, "Muse Glimmer 1.5 · 30B"),
        // Nothing worth its memory reaches 100, so 60 will do.
        ("Apple M5", 10, 32, inkling, 60.0, gemma26),
        // Nor 60: memory decides, and never a model far below what the Mac can hold.
        ("Apple M4", 10, 16, "Qwen 3.5 · 9B", 0.0, "Qwen 3.5 · 9B"),
    ] {
        let [recommended, smartest] = advised(chip, cores, ram, None);
        let (name, speed) = recommended.unwrap();
        assert_eq!(name, first, "{chip} {ram} GB");
        assert!(speed >= at_least, "{chip} {ram} GB: {speed}");
        assert_eq!(smartest.unwrap().0, deepest, "{chip} {ram} GB");
    }

    // 24 GB and 32 GB Pro Macs earn Speed 5/5 and the Fast Badge on Inkling 2 · Mini.
    let empty = tempfile::tempdir().unwrap();
    for ram in [24, 32] {
        let gpu = GpuProfile { chip: "Apple M4 Pro".into(), gpu_cores: Some(20), probed_gb_s: None };
        let catalog = model_catalog_with_pressure(&mac(ram), empty.path(), None, None, &Pace { gpu, advice: None, ..Pace::default() });
        let rec = catalog.iter().find(|m| m.recommended_for_host).unwrap();
        assert_eq!(rec.display_name, "Inkling 2 · Mini", "{ram} GB");
        assert_eq!((rec.speed_grade, rec.is_fast_badge), (5, true), "{ram} GB");
    }
}

#[test]
fn a_servers_advice_is_taken_only_where_it_fits_this_mac() {
    let answer_from = |source: &str, slug: &str, repo: &str| {
        let models = serde_json::json!([
            { "model_slug": slug, "hf_repo": repo, "decode_tok_s": 71.0, "basis": "measured", "source": source },
            { "model_slug": "x", "hf_repo": "mlx-community/Qwen4-35B-A3B-oQ4e-mtp", "decode_tok_s": 900.0, "basis": "calculated" },
        ]);
        let body = serde_json::json!({ "recommended": slug, "deepest": slug, "models": models });
        advised("Apple M4 Max", 40, 64, Advice::parse(&body))[0].clone().unwrap()
    };
    let glimmer = "mlx-community/Muse-Glimmer-1.5-30B-MLX-4bit";
    for source in ["fleet", "lab"] {
        assert_eq!(answer_from(source, "muse", glimmer), ("Muse Glimmer 1.5 · 30B".into(), 71.0));
    }
    let answer = |slug, repo| answer_from("fleet", slug, repo);
    // Too large, too small, one the engine cannot load, or one this app does not know.
    for repo in [
        "mistralai/NemoChonk-Nano-95B-A7B-Preview",
        "mlx-community/Qwen3.5-2B-MLX-4bit",
        "mlx-community/gemma-4-31b-it-4bit",
        "someone/else",
    ] {
        let (name, speed) = answer("m", repo);
        assert_eq!(name, "Mistral 5 · 95B", "{repo}");
        assert!(speed < 300.0, "a speed the server only worked out is not shown: {speed}");
    }
    assert_eq!(Advice::parse(&serde_json::json!({ "error": "down" })), None);
}

#[test]
fn a_16_gb_mac_deep_in_swap_starts_balanced_light_unless_it_has_the_model() {
    let root = tempfile::tempdir().unwrap();
    let under = |swap, pressure| {
        model_catalog_with_pressure(&mac(16), root.path(), Some(swap), Some(pressure), &Pace::default())
    };
    for catalog in [under(3802, "normal"), under(0, "critical")] {
        // Neither Fast nor Balanced asks a swapping 16 GB Mac for a heavy download.
        assert_eq!(picks(&catalog)[0], Some("Qwen 3.5 · 4B"));
        assert_eq!(picks(&catalog)[1], Some("Qwen 3.5 · 4B"));
        let big = catalog.iter().find(|m| m.display_name == "Qwen 3.5 · 9B").unwrap();
        assert_eq!(big.fit, ModelFit::Tight);
        let inkling = catalog.iter().find(|m| m.display_name == "Inkling 2 · Mini").unwrap();
        assert_eq!(inkling.fit, ModelFit::Tight);
    }
    let normal = under(100, "normal");
    assert_eq!(picks(&normal)[1], Some("Qwen 3.5 · 9B"));
    // 9.0 GB Inkling matches 8.07 GB Gemma 3 12B as Tight on 16 GB, Great on 24 GB.
    assert_eq!(normal.iter().find(|m| m.display_name == "Inkling 2 · Mini").unwrap().fit, ModelFit::Tight);
    assert_eq!(
        model_catalog(&mac(24), root.path()).iter().find(|m| m.display_name == "Inkling 2 · Mini").unwrap().fit,
        ModelFit::Great
    );

    // Swapping is what a loaded 6 GB model looks like: it is no reason to download another.
    let dir = root.path().join("mlx-community/Qwen3.5-9B-MLX-4bit");
    write_model(&dir, &BOTH);
    std::fs::write(dir.join("config.json"), r#"{"model_type":"qwen3_5"}"#).unwrap();
    let catalog = under(3802, "normal");
    assert_eq!(picks(&catalog)[1], Some("Qwen 3.5 · 9B"));
    assert!(catalog.iter().any(|m| m.recommended_for_host && m.installed));
}

#[test]
fn a_tier_uses_what_is_on_disk_before_it_downloads() {
    let root = tempfile::tempdir().unwrap();
    let install = |repo: &str, gb: f64, config: &str| {
        let dir = root.path().join(repo);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), config).unwrap();
        let weights = std::fs::File::create(dir.join("model.safetensors")).unwrap();
        weights.set_len((gb * 1e9) as u64).unwrap();
    };
    let at = |ram| model_catalog(&mac(ram), root.path());

    // Neither the learner's own model nor one the engine refuses is ever chosen for them.
    install("My-Finetune", 3.0, r#"{"model_type":"llama"}"#);
    install("google/gemma-4-e2b", 3.0, r#"{"model_type":"gemma4"}"#);
    assert_eq!(picks(&at(16))[0], Some("Qwen 3.5 · 4B"));
    assert_eq!(picks(&at(24))[0], Some("Inkling 2 · Mini"));

    // Lower-ranked and already here beats best and 15 GB away.
    install("mlx-community/gemma-3-12b-it-4bit", 8.07, r#"{"model_type":"gemma3"}"#);
    install("mlx-community/Mistral-7B-Instruct-v0.3-4bit", 4.08, r#"{"model_type":"mistral"}"#);
    let catalog = at(24);
    assert_eq!(picks(&catalog)[..2], [Some("Mistral · 7B"), Some("Gemma 3 · 12B")]);
    let first = catalog.iter().find(|m| m.recommended_for_host).unwrap();
    assert!(first.installed, "the recommendation needs no download");

    // A build from outside the catalog counts by its weight; one this Mac cannot hold does not.
    install("someone/Qwen4-35B-A3B-3bit", 24.0, r#"{"model_type":"qwen4_moe"}"#);
    let smart = at(48).into_iter().find(|m| m.tier_picks == [ModelTier::Smart]);
    assert_eq!(smart.unwrap().id, "Qwen4-35B-A3B-3bit");
    assert_eq!(picks(&at(16))[2], None);
}

#[test]
fn the_catalog_speaks_plainly_and_covers_its_families() {
    let empty = tempfile::tempdir().unwrap();
    let catalog = model_catalog(&mac(32), empty.path());
    let families: std::collections::BTreeSet<&str> =
        catalog.iter().map(|m| &*m.family_label).collect();
    let all = ["DeepSeek", "Gemma", "Inkling", "Mistral", "Muse Glimmer", "Qwen"];
    assert_eq!(families.into_iter().collect::<Vec<_>>(), all);
    for m in &catalog {
        for jargon in ["bit", "Panel", "VLM", "Compact", "Capacity", "A3B", "A4B", "MLX", "VQ", "FitQ", "(", "_"] {
            assert!(!m.display_name.contains(jargon), "{}", m.display_name);
        }
    }
    assert_eq!(catalog.iter().find(|m| m.display_name == "Inkling 2 · Mini").unwrap().size_gb, 9.0);
    assert_eq!(catalog.iter().find(|m| m.display_name == "Mistral 5 · 95B").unwrap().size_gb, 36.4);
    let fit = |name: &str| catalog.iter().find(|m| m.display_name == name).unwrap().fit;
    assert_eq!(fit("Qwen 3.5 · 9B"), ModelFit::Great);
    assert_eq!(fit("Qwen 3.5 · 27B"), ModelFit::Tight);
    assert_eq!(fit("Qwen 4 · 35B"), ModelFit::Needs);
}

#[test]
fn a_native_mistral_release_is_a_complete_model() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("mistralai/NemoChonk-Nano-95B-A7B-Preview");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("consolidated-00001-of-00001.safetensors"), b"weights").unwrap();
    let installed = || {
        let catalog = model_catalog(&mac(64), root.path());
        catalog.iter().any(|m| m.installed && m.display_name == "Mistral 5 · 95B Preview")
    };
    std::fs::write(dir.join("params.json"), r#"{"dim":3072}"#).unwrap();
    assert!(!installed(), "some other params.json");
    let params = r#"{"hybrid_layer_pattern":"M-M*E","gdp":{},"vision_encoder":{}}"#;
    std::fs::write(dir.join("params.json"), params).unwrap();
    assert!(installed());
}

/// The grades a model card shows come from the speed on this Mac: what it did itself, else what
/// the server saw on its like, else what its memory allows.
#[test]
fn a_card_grades_the_speed_of_this_very_mac() {
    let empty = tempfile::tempdir().unwrap();
    let repo = "mlx-community/Qwen4-35B-A3B-oQ4e-mtp";
    let advice = Advice::parse(&serde_json::json!({ "models": [
        { "model_slug": "q", "hf_repo": repo, "decode_tok_s": 71.0, "basis": "measured", "source": "fleet" },
    ]}));
    let card = |chip: &str, advice: Option<Advice>, own: &[(&str, f64)]| {
        let gpu = GpuProfile { chip: chip.into(), gpu_cores: Some(40), probed_gb_s: None };
        let own = own.iter().map(|(repo, speed)| (repo.to_string(), *speed)).collect();
        let pace = Pace { gpu, advice, own, ..Pace::default() };
        let catalog = model_catalog_with_pressure(&mac(64), empty.path(), None, None, &pace);
        catalog.into_iter().find(|m| m.repo_id == repo).unwrap()
    };

    let worked_out = card("Apple M4 Max", None, &[]);
    assert!(!worked_out.speed_measured && worked_out.decode_tok_s == worked_out.estimated_decode_tok_s);
    assert_eq!((worked_out.speed_grade, worked_out.is_fast_badge), (5, true));

    let seen_on_its_like = card("Apple M4 Max", advice.clone(), &[]);
    assert_eq!((seen_on_its_like.decode_tok_s, seen_on_its_like.speed_grade), (Some(71.0), 4));
    let own = card("Apple M4 Max", advice, &[(repo, 22.0)]);
    assert!(own.speed_measured && !own.is_fast_badge);
    assert_eq!((own.decode_tok_s, own.speed_grade), (Some(22.0), 2));
    assert_eq!(own.estimated_decode_tok_s, worked_out.estimated_decode_tok_s);

    // No badge and no grade for a chip nobody knows.
    let unknown = card("Mystery", None, &[]);
    assert_eq!((unknown.decode_tok_s, unknown.speed_grade, unknown.is_fast_badge), (None, 0, false));
    assert!(CATALOG.iter().all(|e| (1..=5).contains(&e.intelligence)));
}

/// A model under two billion parameters is fast everywhere and helps nobody who can run more.
#[test]
fn a_tiny_model_is_put_forward_only_where_little_else_fits() {
    let tiny = "mlx-community/Qwen3.5-0.8B-MLX-4bit";
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(tiny);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), r#"{"model_type":"qwen3_5"}"#).unwrap();
    std::fs::File::create(dir.join("model.safetensors")).unwrap().set_len(600_000_000).unwrap();
    let card = |ram| {
        let gpu = GpuProfile { chip: "Apple M4 Max".into(), gpu_cores: Some(40), probed_gb_s: None };
        let pace = Pace { gpu, ..Pace::default() };
        let catalog = model_catalog_with_pressure(&mac(ram), root.path(), None, None, &pace);
        catalog.into_iter().find(|m| m.repo_id == tiny).unwrap()
    };
    let roomy = card(64);
    assert!(roomy.installed && roomy.tiny_for_host);
    assert!(!roomy.is_fast_badge && !roomy.recommended_for_host && roomy.tier_picks.is_empty());
    let small = card(8);
    assert!(!small.tiny_for_host && small.is_fast_badge);
}

/// What each of these reads for a token, as an M5 Pro's memory allows it: none is judged by the
/// size of its file.
#[test]
fn models_that_read_part_of_their_file_are_judged_by_that_part() {
    let empty = tempfile::tempdir().unwrap();
    let gpu = GpuProfile { chip: "Apple M5 Pro".into(), gpu_cores: Some(20), probed_gb_s: None };
    let catalog = model_catalog_with_pressure(&mac(64), empty.path(), None, None, &Pace { gpu, ..Pace::default() });
    for (repo, tok_s) in [
        ("mlx-community/gemma-4-26b-a4b-it-4bit", 108.0),
        // With its drafter.
        ("mlx-community/Qwen4-35B-A3B-oQ4e-mtp", 100.7),
        ("mlx-community/Qwen3.5-35B-A3B-4bit", 129.3),
        ("mlx-community/gemma-4-e2b-it-4bit", 191.9),
        ("mlx-community/gemma-4-e4b-it-4bit", 94.1),
        ("mlx-community/gemma-4-31b-it-4bit", 14.2),
        ("mlx-community/Qwen3.5-27B-4bit", 17.0),
    ] {
        let card = catalog.iter().find(|m| m.repo_id == repo).unwrap_or_else(|| panic!("{repo} is listed"));
        let speed = card.decode_tok_s.unwrap();
        assert!((speed - tok_s).abs() <= 0.3, "{repo}: {speed}, not {tok_s}");
        assert!(!card.speed_measured, "{repo}");
    }
}

#[test]
fn no_advice_puts_a_tiny_model_forward_from_12_gb_up() {
    let empty = tempfile::tempdir().unwrap();
    let gpu = GpuProfile { chip: "Apple M4 Pro".into(), gpu_cores: Some(20), probed_gb_s: None };
    for repo in ["mlx-community/gemma-3-1b-it-4bit", "mlx-community/Qwen3.5-0.8B-MLX-4bit"] {
        let advice = Advice { recommended: Some(repo.into()), deepest: Some(repo.into()), measured: vec![(repo.into(), 400.0)] };
        for ram in [16, 24, 32] {
            let pace = Pace { gpu: gpu.clone(), advice: Some(advice.clone()), ..Pace::default() };
            let catalog = model_catalog_with_pressure(&mac(ram), empty.path(), None, None, &pace);
            let marked: Vec<_> = catalog.iter().filter(|m| m.recommended_for_host || m.deepest_for_host).collect();
            assert!(!marked.is_empty() && marked.iter().all(|m| !m.tiny_for_host), "{repo} on {ram} GB: {marked:?}");
        }
    }

    for (ram, tiny) in [(8, false), (11, false), (12, true), (16, true)] {
        let catalog = model_catalog(&mac(ram), empty.path());
        let gemma = catalog.iter().find(|m| m.display_name == "Gemma 3 · 1B").unwrap();
        assert_eq!(gemma.tiny_for_host, tiny, "{ram} GB");
        let two_billion = catalog.iter().find(|m| m.display_name == "Qwen 3.5 · 2B").unwrap();
        assert!(!two_billion.tiny_for_host, "{ram} GB");
    }
}
