//! Shared local control-plane & IPC contract used by the desktop app, headless runner,
//! and the unified MCP bridge (`didactum-mcp`).
//!
//! Having a single source of truth for data-directory naming and the Unix socket filename
//! prevents drift such as the `com.didactum.app` vs `didactum` discovery mismatch.

use std::ffi::OsStr;
use std::path::PathBuf;

/// Canonical directory name under the platform application-data folder.
pub const DATA_DIR_NAME: &str = crate::brand::SLUG;

/// Unix domain socket filename for local IPC control (`<data_dir>/control.sock`).
pub const CONTROL_SOCK_NAME: &str = "control.sock";

fn non_empty_os(val: Option<&OsStr>) -> Option<&OsStr> {
    val.filter(|v| !v.is_empty())
}

/// `<home>/Library/Application Support/<slug>`, for a caller that knows the home folder.
#[cfg(any(target_os = "macos", test))]
pub fn macos_data_dir(home: Option<&OsStr>) -> Option<PathBuf> {
    let home = non_empty_os(home)?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join(DATA_DIR_NAME),
    )
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn xdg_data_dir(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(xdg) = non_empty_os(xdg_data_home) {
        let p = std::path::Path::new(xdg);
        if p.is_absolute() {
            return Some(p.join(DATA_DIR_NAME));
        }
    }
    let home = non_empty_os(home)?;
    Some(
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join(DATA_DIR_NAME),
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_data_dir(appdata: Option<&OsStr>) -> Option<PathBuf> {
    let appdata = non_empty_os(appdata)?;
    Some(PathBuf::from(appdata).join(DATA_DIR_NAME))
}

/// Returns the platform-default data directory without adding external dependencies:
/// - macOS: `~/Library/Application Support/<slug>`
/// - Linux/other Unix: `$XDG_DATA_HOME/<slug>` (if absolute) or `~/.local/share/<slug>`
/// - Windows: `%APPDATA%\<slug>`
pub fn default_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME");
        macos_data_dir(home.as_deref())
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA");
        windows_data_dir(appdata.as_deref())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let xdg = std::env::var_os("XDG_DATA_HOME");
        let home = std::env::var_os("HOME");
        xdg_data_dir(xdg.as_deref(), home.as_deref())
    }
}

/// Default local Unix socket path `<default_data_dir>/control.sock`.
pub fn default_control_sock_path() -> Option<PathBuf> {
    default_data_dir().map(|d| d.join(CONTROL_SOCK_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_constants_match_contract() {
        assert_eq!(DATA_DIR_NAME, crate::brand::SLUG);
        assert_eq!(CONTROL_SOCK_NAME, "control.sock");
    }

    #[test]
    fn data_dir_helpers_use_the_slug_not_the_bundle_id() {
        let mac = macos_data_dir(Some(OsStr::new("/home/example"))).unwrap();
        assert_eq!(
            mac,
            PathBuf::from("/home/example/Library/Application Support").join(DATA_DIR_NAME)
        );
        assert_eq!(macos_data_dir(None), None);
        assert_eq!(macos_data_dir(Some(OsStr::new(""))), None);

        let xdg_custom = xdg_data_dir(
            Some(OsStr::new("/var/lib/study")),
            Some(OsStr::new("/home/ada")),
        )
        .unwrap();
        assert_eq!(xdg_custom, PathBuf::from("/var/lib/study").join(DATA_DIR_NAME));

        // Relative XDG_DATA_HOME is ignored per XDG spec, falling back to $HOME/.local/share.
        let xdg_rel = xdg_data_dir(
            Some(OsStr::new("relative/path")),
            Some(OsStr::new("/home/ada")),
        )
        .unwrap();
        assert_eq!(xdg_rel, PathBuf::from("/home/ada/.local/share").join(DATA_DIR_NAME));

        let xdg_fallback = xdg_data_dir(None, Some(OsStr::new("/home/ada"))).unwrap();
        assert_eq!(
            xdg_fallback,
            PathBuf::from("/home/ada/.local/share").join(DATA_DIR_NAME)
        );

        let win = windows_data_dir(Some(OsStr::new("C:\\Users\\ada\\AppData\\Roaming"))).unwrap();
        assert_eq!(
            win,
            PathBuf::from("C:\\Users\\ada\\AppData\\Roaming").join(DATA_DIR_NAME)
        );
    }
}
