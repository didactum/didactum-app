use std::ffi::OsString;

use super::*;

fn config() -> LaunchConfig {
    LaunchConfig {
        binary: "/x/server".into(),
        host: "0.0.0.0".into(),
        port: 4321,
        base_dir: "/tmp/base".into(),
        models_dir: "/tmp/models".into(),
        api_key: Some("secret".into()),
        offline: true,
        ..LaunchConfig::default()
    }
}

#[test]
fn dade_launch_flags_and_key() {
    let spec = DadeEngine.launch_spec(&config());
    let base = [
        "--host",
        "0.0.0.0",
        "--port",
        "4321",
        "--kv-quant",
        "tq4",
        "--vision",
        "auto",
        "--no-ssd-cache",
        "--model-dir",
    ];
    assert_eq!(spec.args[..10], base);
    assert_eq!(spec.args[10..], ["/tmp/models", "--no-load"]);
    let var = |name: &str, value: Option<&str>| (name.to_string(), value.map(OsString::from));
    assert_eq!(
        spec.env,
        [
            var("OXIL_BINARY_ARCHIVE_MAX_MB", None),
            var("DADE_BINARY_ARCHIVE_MAX_MB", Some("256")),
            var("OXIL_API_KEY", None),
            var("DADE_API_KEY", Some("secret")),
        ]
    );
    let keyless = DadeEngine.launch_spec(&LaunchConfig {
        api_key: None,
        ..config()
    });
    assert_eq!(keyless.env[3], var("DADE_API_KEY", None));
    let panel = DadeEngine.launch_spec(&LaunchConfig {
        panel_dir: Some("/tmp/base/panel".into()),
        ..config()
    });
    assert_eq!(panel.args[10..], ["/tmp/base/panel"]);
}

#[test]
fn omlx_keeps_its_own_command_line() {
    let spec = OmlxEngine.launch_spec(&config());
    assert_eq!(spec.args[..4], ["serve", "--headless", "--host", "0.0.0.0"]);
    let env = |name: &str| {
        spec.env
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(env("OMLX_API_KEY"), Some(Some("secret".into())));
    assert_eq!(env("HF_HUB_OFFLINE"), Some(Some("1".into())));
    assert_eq!(env("OMLX_TRUST_REMOTE_CODE"), Some(None));
    assert_eq!(env("DADE_API_KEY"), None);
}

#[test]
fn debug_output_never_holds_the_key() {
    let shown = [
        format!("{:?}", config()),
        format!("{:?}", DadeEngine.launch_spec(&config())),
        format!("{:?}", OmlxEngine.launch_spec(&config())),
    ];
    for text in shown {
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
    }
}

#[test]
fn dade_serves_its_families_and_leaves_the_rest_to_omlx() {
    for id in [
        "ukisai/Swift-Qwen4-35B-A3B-MLX-4bit",
        "oxil-engine/NemoChonk-Nano-95B",
        "Mistral-5-Nano",
        "meta/Muse-Glimmer-1.5-30B",
        "mlx-community/Qwen3-4B-4bit",
        "Qwen2-7B",
        "Llama-3.1-8B",
        "gemma-3-12b",
        "gemma2-9b",
        "mlx-community/Qwen3.5-4B-MLX-4bit",
        "mlx-community/Qwen3.5-9B-MLX-4bit",
        "Qwen3-5-4B",
        "Qwen35-4B",
        "Qwen 3 5 4B",
        "qwen3_5",
        "qwen3_5_text",
        "qwen3_vl",
        "gemma4",
        "gemma-4-26B-A4B-it-4bit",
        "qwen4",
        "mistral5",
        "muse_glimmer",
        "inkling2",
        "Qwen3-VL-8B",
        "mlx-community/Qwen4-35B-A3B-oQ4e-mtp",
    ] {
        assert!(DadeEngine.supports_model(id, None), "{id}");
    }
    for id in [
        "google/gemma-4-12b",
        "mlx-community/gemma-4-e4b-it-4bit",
        "lmstudio-community/gemma-4-12B-it-MLX-4bit",
        "thinkingmachines/Inkling-Small",
        "mlx-community/Inkling-2-Mini-oQ4e-mtp",
        "Qwen3_8-27B",
        "Qwen3.8-27B-oQ4e-mtp",
        "some/other-model",
    ] {
        assert!(!DadeEngine.supports_model(id, None), "{id}");
    }
}

#[test]
fn config_json_outranks_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let check = |config: &str, id: &str| {
        std::fs::write(dir.path().join("config.json"), config).unwrap();
        DadeEngine.supports_model(id, Some(dir.path()))
    };
    assert!(check(r#"{"model_type":"qwen4_moe"}"#, "renamed"));
    assert!(check(r#"{"model_type":"qwen4_moe_text"}"#, "renamed"));
    assert!(check(
        r#"{"text_config":{"model_type":"gemma3_text"}}"#,
        "renamed"
    ));
    assert!(check(
        r#"{"model_type":"gemma4","text_config":{"enable_moe_block":true}}"#,
        "renamed"
    ));
    for kind in [
        "qwen3_5",
        "qwen3_5_text",
        "qwen3_vl",
        "qwen3_vl_text",
        "qwen4",
        "mistral5",
        "mistral_large5",
        "muse_glimmer",
        "inkling2",
        "phi3",
        "phi4",
    ] {
        assert!(
            check(&format!(r#"{{"model_type":"{kind}"}}"#), "renamed"),
            "{kind}"
        );
    }
    for kind in ["qwen3_5_moe", "gemma4", "gemma4_text", "inkling_mm_model"] {
        assert!(
            !check(&format!(r#"{{"model_type":"{kind}"}}"#), "Qwen3.5-4B"),
            "{kind}"
        );
    }
    assert!(!check(
        r#"{"model_type":"qwen3","dflash_config":{}}"#,
        "Qwen3-DFlash"
    ));
    assert!(check("{}", "Qwen3-4B"));
}

#[test]
fn each_engine_reads_health() {
    let ready = |model: &str| HealthProbe::Ready {
        default_model: Some(model.into()),
        version: Some("0.2.3".into()),
    };
    let dade = br#"{"status":"ok","version":"0.2.3","loaded_model":"a"}"#;
    assert_eq!(DadeEngine.parse_health(200, dade), ready("a"));
    let omlx = br#"{"status":"healthy","version":"0.2.3","default_model":"b"}"#;
    assert_eq!(DadeEngine.parse_health(200, omlx), ready("b"));
    assert_eq!(OmlxEngine.parse_health(200, omlx), ready("b"));
    for engine in [&OmlxEngine as &dyn LocalEngine, &DadeEngine] {
        assert_eq!(
            engine.parse_health(503, br#"{"status":"loading"}"#),
            HealthProbe::Loading
        );
        assert!(matches!(
            engine.parse_health(503, b"busy"),
            HealthProbe::Down(_)
        ));
        assert!(matches!(
            engine.parse_health(500, b""),
            HealthProbe::Down(_)
        ));
    }
}

#[test]
fn preference_comes_from_the_variable_only_when_it_names_an_engine() {
    assert_eq!(parse_preference(Some(" DADE ")), Some(EngineKind::Dade));
    assert_eq!(parse_preference(Some("oxil")), Some(EngineKind::Dade));
    assert_eq!(parse_preference(Some("omlx")), Some(EngineKind::Omlx));
    assert_eq!(parse_preference(Some("x")), None);
    assert_eq!(parse_preference(None), None);
}
