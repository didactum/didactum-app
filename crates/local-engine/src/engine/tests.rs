use std::ffi::OsString;

use super::*;

fn config() -> LaunchConfig {
    LaunchConfig {
        binary: "/x/server".into(),
        host: "0.0.0.0".into(),
        port: 4321,
        models_dir: "/tmp/models".into(),
        api_key: Some("secret".into()),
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
    let var = |name: &str, value: &str| (name.to_string(), Some(OsString::from(value)));
    let gone = |name: &str| (name.to_string(), None);
    let no_capture = [gone("MTL_CAPTURE_ENABLED"), gone("MTL_DEBUG_LAYER"), gone("MTL_SHADER_VALIDATION")];
    assert_eq!(spec.env[..3], no_capture);
    assert_eq!(spec.env[3..], [var("DADE_API_KEY", "secret")]);
    let keyless = DadeEngine.launch_spec(&LaunchConfig {
        api_key: None,
        ..config()
    });
    // Without a key of its own, no inherited one may stand in.
    assert_eq!(keyless.env[3..], [gone("DADE_API_KEY")]);
    let panel = DadeEngine.launch_spec(&LaunchConfig {
        panel_dir: Some("/tmp/base/panel".into()),
        ..config()
    });
    assert_eq!(panel.args[10..], ["/tmp/base/panel"]);
    let safe = DadeEngine.launch_spec(&LaunchConfig {
        safe_mode: true,
        ..config()
    });
    assert_eq!(safe.args[10..], ["/tmp/models", "--no-load", "--no-dflash"]);
    assert!(safe.env.contains(&var("DADE_NO_METAL4_NAX", "1")));
}

#[test]
fn debug_output_never_holds_the_key() {
    let shown = [
        format!("{:?}", config()),
        format!("{:?}", DadeEngine.launch_spec(&config())),
    ];
    for text in shown {
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
    }
}

#[test]
fn dade_serves_its_families_and_no_others() {
    for id in [
        "ukisai/Swift-Qwen4-35B-A3B-MLX-4bit",
        "lmstudio-community/Inkling-2-Mini-MLX-4bit",
        "mlx-community/Qwen3.5-27B-4bit",
        "mistralai/NemoChonk-Nano-95B",
        "Mistral-5-Nano",
        "mlx-community/Mistral-7B-Instruct-v0.3-4bit",
        "meta/Muse-Glimmer-1.5-30B",
        "mlx-community/Qwen3-4B-4bit",
        "Qwen2-7B",
        "Llama-3.1-8B",
        "gemma-3-12b",
        "gemma2-9b",
        "mlx-community/Qwen3.5-4B-MLX-4bit",
        "Qwen3-5-4B",
        "Qwen35-4B",
        "Qwen 3 5 4B",
        "qwen3_5",
        "qwen3_vl",
        "gemma-4-26B-A4B-it-4bit",
        "Ouro-1.4B",
        "DeepSeek-V4.1-Flash",
        "deepseek_v41",
        "DeepSeekV41",
        "Qwen3-VL-8B",
        "mlx-community/Qwen4-35B-A3B-oQ4e-mtp",
        "Inkling-2-Mini-VQ2",
        "Mistral-5-Nano-95B-FitQ",
    ] {
        assert!(DadeEngine.supports_model(id, None), "{id}");
    }
    for id in [
        "google/gemma-4-12b",
        "google/gemma-4-9b",
        "gemma4",
        "mlx-community/gemma-4-e4b-it-4bit",
        "lmstudio-community/gemma-4-12B-it-MLX-4bit",
        "thinkingmachines/Inkling-Small",
        "mlx-community/Inkling-2-Mini-oQ4e-mtp",
        "mlx-community/Qwen3.5-35B-A3B-4bit",
        "microsoft/Phi-4-mini",
        "Qwen3_8-27B",
        "Qwen3.8-27B-oQ4e-mtp",
        "some/other-model",
    ] {
        assert!(!DadeEngine.supports_model(id, None), "{id}");
    }
}

#[test]
fn the_models_own_files_outrank_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let check = |config: &str, id: &str| {
        std::fs::write(dir.path().join("config.json"), config).unwrap();
        DadeEngine.supports_model(id, Some(dir.path()))
    };
    let of = |kind: &str| format!(r#"{{"model_type":"{kind}"}}"#);
    for kind in [
        "qwen2",
        "qwen3",
        "qwen3_5",
        "qwen3_5_text",
        "qwen3_vl",
        "qwen3_vl_text",
        "qwen4_moe",
        "qwen4_moe_text",
        "llama",
        "gemma2",
        "gemma3",
        "gemma3_text",
        "mistral",
        "mistral_large5",
        "muse_glimmer",
        "muse_glimmer_text",
        "ouro",
        "deepseek_v41",
    ] {
        assert!(check(&of(kind), "renamed"), "{kind}");
    }
    for kind in [
        "qwen3_5_moe",
        "qwen4",
        "mistral5",
        "inkling2",
        "inkling_mm_model",
        "phi3",
        "phi4",
        "gemma4",
        "gemma4_text",
    ] {
        assert!(!check(&of(kind), "Qwen3.5-4B"), "{kind}");
    }
    assert!(check(
        r#"{"text_config":{"model_type":"gemma3_text"}}"#,
        "renamed"
    ));
    let gemma4 = |extra: &str| {
        let config = format!(
            r#"{{"model_type":"gemma4","text_config":{{"enable_moe_block":true{extra}}}}}"#
        );
        check(&config, "renamed")
    };
    assert!(gemma4(""));
    assert!(gemma4(
        r#","num_kv_shared_layers":0,"use_bidirectional_attention":"vision""#
    ));
    for refused in [
        r#","hidden_size_per_layer_input":256"#,
        r#","num_kv_shared_layers":2"#,
        r#","use_double_wide_mlp":true"#,
        r#","attention_bias":true"#,
        r#","use_bidirectional_attention":"all""#,
    ] {
        assert!(!gemma4(refused), "{refused}");
    }
    assert!(!check(
        r#"{"model_type":"qwen3","dflash_config":{}}"#,
        "Qwen3-DFlash"
    ));
    assert!(check("{}", "Qwen3-4B"));

    // Native Mistral 5 has `params.json` and no `config.json`.
    std::fs::remove_file(dir.path().join("config.json")).unwrap();
    let params = |body: &str| {
        std::fs::write(dir.path().join("params.json"), body).unwrap();
        DadeEngine.supports_model("renamed", Some(dir.path()))
    };
    assert!(params(r#"{"hybrid_layer_pattern":"M*-","gdp":{}}"#));
    assert!(!params(r#"{"hybrid_layer_pattern":"M*-"}"#));
}

#[test]
fn health_answers_are_read() {
    let ready = |model: &str| HealthProbe::Ready {
        default_model: Some(model.into()),
        version: Some("0.2.3".into()),
        gpu_stalled: false,
    };
    let dade = br#"{"status":"ok","version":"0.2.3","loaded_model":"a"}"#;
    assert_eq!(DadeEngine.parse_health(200, dade), ready("a"));
    let other = br#"{"status":"healthy","version":"0.2.3","default_model":"b"}"#;
    assert_eq!(DadeEngine.parse_health(200, other), ready("b"));
    assert_eq!(
        DadeEngine.parse_health(503, br#"{"status":"loading"}"#),
        HealthProbe::Loading
    );
    for (status, body) in [(503, &b"busy"[..]), (500, b"")] {
        assert!(matches!(
            DadeEngine.parse_health(status, body),
            HealthProbe::Down(_)
        ));
    }
}
