//! The app and the MCP sidecar must open the same library. One test: it sets process env.

use didactum_desktop_lib::mcp_control::CONTROL_FILENAME;
use didactum_desktop_lib::state::{default_control_file_path, AppStateConfig};

#[test]
fn app_and_mcp_sidecar_resolve_the_same_data_dir() {
    let dir = std::env::temp_dir().join(format!("didactum-data-root-{}", std::process::id()));
    std::env::set_var("DIDACTUM_DATA_DIR", &dir);
    assert_eq!(AppStateConfig::from_env().data_dir, dir);
    assert_eq!(default_control_file_path(), dir.join(CONTROL_FILENAME));

    // Blank means unset for both.
    std::env::set_var("DIDACTUM_DATA_DIR", "");
    let fallback = AppStateConfig::from_env().data_dir;
    assert_ne!(fallback, dir);
    assert_eq!(default_control_file_path(), fallback.join(CONTROL_FILENAME));
}
