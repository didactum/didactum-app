//! The app and the MCP sidecar must open the same library. One test: it sets process env.

use didactum_desktop_lib::state::AppStateConfig;

#[test]
fn app_and_mcp_sidecar_resolve_the_same_data_dir() {
    let dir = std::env::temp_dir().join(format!("didactum-data-root-{}", std::process::id()));
    std::env::set_var("DIDACTUM_DATA_DIR", &dir);
    assert_eq!(AppStateConfig::from_env().data_dir, dir);

    // Blank means unset for both.
    std::env::set_var("DIDACTUM_DATA_DIR", "");
    let fallback = AppStateConfig::from_env().data_dir;
    assert_ne!(fallback, dir);
}
