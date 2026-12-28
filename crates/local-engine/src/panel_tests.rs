use serde::Deserialize;

use super::*;
use crate::catalog::DUAL_MODEL_TIERS;

/// `dade`'s `mix` schema, field for field, unknown fields refused as it refuses them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PanelConfig {
    members: Vec<Member>,
    #[serde(default)]
    panel_fit: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    family_id: String,
    host_id: String,
    endpoint: Endpoint,
    max_concurrent_traces: usize,
    ram_budget_bytes: u64,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Endpoint {
    Local { model_path: PathBuf },
}

fn mac(total_ram_gb: f64) -> HardwareProfile {
    let bytes = total_ram_gb as u64 * (1 << 30);
    crate::hardware::classify_hardware("arm64", "15.0", bytes, None, 0)
}

/// A sparse model folder of the published size.
fn install(models: &Path, repo: &str, gb: f64, config: &str) {
    let dir = models.join(repo);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), config).unwrap();
    let weights = std::fs::File::create(dir.join("model.safetensors")).unwrap();
    weights.set_len((gb * 1e9).round() as u64).unwrap();
}

fn read(file: &Path) -> PanelConfig {
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

fn leaves(panel: &PanelConfig) -> Vec<String> {
    panel
        .members
        .iter()
        .map(|m| {
            let Endpoint::Local { model_path } = &m.endpoint;
            model_path.file_name().unwrap().to_string_lossy().into()
        })
        .collect()
}

#[test]
fn each_ram_tier_has_its_own_pair_of_families() {
    let pair = |ram| dual_model_tier(ram).map(|t| (t.lead, t.verifier));
    for (ram, tier) in [(8.0, 0), (16.0, 1), (24.0, 2)] {
        let want = DUAL_MODEL_TIERS[tier];
        assert_eq!(pair(ram), Some((want.lead, want.verifier)), "{ram}");
        assert_ne!(model_family(want.lead), model_family(want.verifier));
    }
    assert_eq!(pair(36.0), None);
}

/// Published `.safetensors` bytes of each tier's lead and verifier.
const PUBLISHED: [(f64, [u64; 2]); 3] = [
    (8.0, [1_722_271_785, 1_807_496_278]),
    (16.0, [3_034_300_695, 3_400_569_562]),
    (24.0, [5_950_221_072, 8_028_675_248]),
];

#[test]
fn every_tier_emits_its_published_pair_in_the_exact_schema_and_it_loads() {
    for ((ram, bytes), want) in PUBLISHED.into_iter().zip(DUAL_MODEL_TIERS) {
        let dir = tempfile::tempdir().unwrap();
        let (models, panel) = (dir.path().join("models"), dir.path().join("panel"));
        for (repo, bytes) in [want.lead, want.verifier].into_iter().zip(bytes) {
            install(&models, repo, bytes as f64 / 1e9, "{}");
            assert!(DadeEngine.supports_model(repo, None), "{repo}");
        }
        let file = sync_dual_panel(&mac(ram), &models, &panel)
            .unwrap()
            .unwrap();
        let written = read(&file);
        let leaf = |repo: &str| repo.rsplit('/').next().unwrap().to_string();
        assert_eq!(leaves(&written), [leaf(want.lead), leaf(want.verifier)]);
        let [lead, verifier] = &written.members[..] else {
            panic!("two members");
        };
        assert_ne!(lead.family_id, verifier.family_id);
        assert_eq!(lead.family_id, "qwen");
        assert_eq!([lead.ram_budget_bytes, verifier.ram_budget_bytes], bytes);
        assert_eq!((&*lead.host_id, lead.max_concurrent_traces), ("local", 1));
        assert_eq!(written.panel_fit, None, "no fit is invented");

        std::fs::write(panel.join(PANEL_FIT_FILE), "{}").unwrap();
        sync_dual_panel(&mac(ram), &models, &panel).unwrap();
        assert_eq!(read(&file).panel_fit, Some(PANEL_FIT_FILE.into()));
        assert!(servable(&panel, ram), "{ram}");
    }
}

#[test]
fn weights_over_the_ledger_ceiling_are_neither_emitted_nor_served() {
    let dir = tempfile::tempdir().unwrap();
    let (models, panel) = (dir.path().join("models"), dir.path().join("panel"));
    let tier = DUAL_MODEL_TIERS[0];
    // 3.76 GiB is all an 8 GB Mac's ledger leaves for weights.
    install(&models, tier.lead, 3.0, "{}");
    install(&models, tier.verifier, 1.1, "{}");
    assert_eq!(sync_dual_panel(&mac(8.0), &models, &panel).unwrap(), None);
    install(&models, tier.verifier, 1.0, "{}");
    let file = sync_dual_panel(&mac(8.0), &models, &panel).unwrap();
    assert_eq!(read(&file.unwrap()).members.len(), 2);
    std::fs::write(panel.join(PANEL_FIT_FILE), "{}").unwrap();
    sync_dual_panel(&mac(8.0), &models, &panel).unwrap();
    assert!(servable(&panel, 8.0));
    assert!(!servable(&panel, 4.0), "the same panel on a smaller Mac");
}

#[test]
fn fewer_than_two_families_removes_the_stale_panel() {
    let dir = tempfile::tempdir().unwrap();
    let (models, panel) = (dir.path().join("models"), dir.path().join("panel"));
    let sync = || sync_dual_panel(&mac(16.0), &models, &panel).unwrap();
    assert_eq!(sync(), None);
    install(&models, DUAL_MODEL_TIERS[1].lead, 3.06, "{}");
    install(&models, DUAL_MODEL_TIERS[2].lead, 5.98, "{}");
    assert_eq!(sync(), None, "two Qwens are one family");
    install(&models, DUAL_MODEL_TIERS[1].verifier, 5.18, "{}");
    let file = sync().unwrap();
    std::fs::remove_dir_all(models.join(DUAL_MODEL_TIERS[1].verifier)).unwrap();
    assert_eq!(sync(), None);
    assert!(!file.exists());
}

#[test]
fn only_a_fitted_panel_of_models_dade_takes_is_served() {
    let dir = tempfile::tempdir().unwrap();
    let (models, panel) = (dir.path().join("models"), dir.path().join("panel"));
    let tier = DUAL_MODEL_TIERS[1];
    let routed = r#"{"model_type":"gemma4","text_config":{"enable_moe_block":true}}"#;
    install(&models, tier.lead, 3.06, r#"{"model_type":"qwen3_5"}"#);
    install(&models, tier.verifier, 5.18, routed);
    let sync = || sync_dual_panel(&mac(16.0), &models, &panel).unwrap();
    sync();
    assert!(!servable(&panel, 16.0), "no fit");
    std::fs::write(panel.join(PANEL_FIT_FILE), "{}").unwrap();
    sync();
    assert!(servable(&panel, 16.0));
    install(&models, tier.verifier, 5.18, r#"{"model_type":"gemma4"}"#);
    assert!(!servable(&panel, 16.0), "dense Gemma 4 does not load");
}
