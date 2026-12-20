//! Shared local control-plane & IPC contract used by the desktop app, headless runner,
//! and the unified MCP bridge (`didactum-mcp`).
//!
//! Having a single source of truth for data-directory naming, control-file schema,
//! loopback URL validation, and Kiosk capability tiers prevents drift such as the
//! `com.didactum.app` vs `didactum` discovery mismatch.

use std::ffi::OsStr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Canonical directory name under the platform application-data folder.
pub const DATA_DIR_NAME: &str = "didactum";

/// Discovery file written by the loopback MCP control server (`<data_dir>/mcp-control.json`).
pub const CONTROL_FILENAME: &str = "mcp-control.json";

/// Unix domain socket filename for local IPC control (`<data_dir>/control.sock`).
pub const CONTROL_SOCK_NAME: &str = "control.sock";

/// Default loopback bind address for local control and stage HTTP servers.
pub const DEFAULT_LOOPBACK_HOST: &str = "127.0.0.1";

/// Schema of `<data_dir>/mcp-control.json` written by the running Didactum process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlFileRecord {
    pub url: String,
    pub token: String,
    pub pid: u32,
    pub version: String,
    pub mode: String,
}

/// Capability tier governing whether a local control command may execute while Kiosk Mode
/// is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityScope {
    /// Live tutoring operations: read-only study/status queries plus live canvas/stage/sheet
    /// tutoring RPCs (`stage_rpc`, `sheet_*`). Allowed while Kiosk Mode is active.
    TutorLive,
    /// General app, library, profile, model, or settings mutations. Blocked in Kiosk Mode
    /// unless explicitly overridden.
    AppControl,
    /// Kiosk lock/password administration (`kiosk_set_password`, `kiosk_set_auto_enter`,
    /// `kiosk_enable`, `kiosk_disable`). Always requires explicit kiosk-admin permission.
    KioskAdmin,
}

impl CapabilityScope {
    /// Whether commands in this capability tier are permitted while Kiosk Mode is active.
    pub const fn allows_in_kiosk(self) -> bool {
        matches!(self, Self::TutorLive)
    }
}

/// Validates that `raw` is strictly a loopback `http://` URL pointing to one of:
/// - `http://127.0.0.1:<1..=65535>`
/// - `http://localhost:<1..=65535>`
/// - `http://[::1]:<1..=65535>`
///
/// Rejects non-HTTP schemes, userinfo (`@`), query strings (`?`), fragments (`#`),
/// non-root paths, backslashes, port `0`, missing/malformed ports, and any non-loopback host.
/// Returns the canonical normalized `http://<host>:<port>` URL string on success.
pub fn validate_loopback_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("loopback URL is empty".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("loopback URL contains whitespace or control characters".to_string());
    }
    if trimmed.contains('\\') {
        return Err(format!(
            "backslash not allowed in loopback URL '{trimmed}'"
        ));
    }

    let rest = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        &trimmed[7..]
    } else {
        return Err(format!(
            "loopback URL must use http:// scheme, got '{trimmed}'"
        ));
    };

    if rest.contains('?') || rest.contains('#') {
        return Err(format!(
            "query or fragment not allowed in loopback URL '{trimmed}'"
        ));
    }

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if !path.is_empty() && path != "/" {
        return Err(format!(
            "unexpected path '{path}' in loopback URL '{trimmed}'"
        ));
    }
    if authority.contains('@') {
        return Err(format!(
            "userinfo not allowed in loopback URL '{trimmed}'"
        ));
    }

    let (host, port_str) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((ipv6_host, after_bracket)) = bracketed.split_once(']') else {
            return Err(format!("malformed IPv6 host in loopback URL '{trimmed}'"));
        };
        let Some(port_s) = after_bracket.strip_prefix(':') else {
            return Err(format!("missing explicit port in loopback URL '{trimmed}'"));
        };
        (ipv6_host, port_s)
    } else {
        let Some((h, port_s)) = authority.rsplit_once(':') else {
            return Err(format!("missing explicit port in loopback URL '{trimmed}'"));
        };
        if h.contains(':') {
            return Err(format!(
                "unbracketed IPv6 or invalid authority in loopback URL '{trimmed}'"
            ));
        }
        (h, port_s)
    };

    if port_str.is_empty()
        || !port_str.bytes().all(|b| b.is_ascii_digit())
        || port_str.starts_with('0')
    {
        return Err(format!(
            "invalid port '{port_str}' in loopback URL '{trimmed}'"
        ));
    }
    let port: u16 = port_str.parse().map_err(|_| {
        format!("port '{port_str}' out of 1..=65535 range in loopback URL '{trimmed}'")
    })?;
    if port == 0 {
        return Err(format!(
            "port must be non-zero in loopback URL '{trimmed}'"
        ));
    }

    if host == DEFAULT_LOOPBACK_HOST {
        Ok(format!("http://{DEFAULT_LOOPBACK_HOST}:{port}"))
    } else if host.eq_ignore_ascii_case("localhost") {
        Ok(format!("http://localhost:{port}"))
    } else if host == "::1" {
        Ok(format!("http://[::1]:{port}"))
    } else {
        Err(format!(
            "host '{host}' is not loopback (only 127.0.0.1, localhost, or [::1] allowed)"
        ))
    }
}

fn is_valid_cmd_suffix(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Classifies a control command name into its [`CapabilityScope`].
///
/// Unknown commands fail closed as [`CapabilityScope::AppControl`].
pub fn command_scope(cmd: &str) -> CapabilityScope {
    let cmd = cmd.trim();
    if matches!(
        cmd,
        "kiosk_set_password" | "kiosk_set_auto_enter" | "kiosk_enable" | "kiosk_disable"
    ) {
        return CapabilityScope::KioskAdmin;
    }

    if cmd == "stage_rpc"
        || cmd.strip_prefix("sheet_").is_some_and(is_valid_cmd_suffix)
        || is_read_only_tutor_command(cmd)
    {
        return CapabilityScope::TutorLive;
    }

    CapabilityScope::AppControl
}

fn is_read_only_tutor_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "get_app_info"
            | "get_settings"
            | "omlx_status"
            | "omlx_models"
            | "agy_status"
            | "claude_status"
            | "engines_status"
            | "app_update_status"
            | "kiosk_status"
            | "profiles_list"
            | "get_learner_profile"
            | "list_subjects_tree"
            | "syllabus_list"
            | "syllabus_get_active"
            | "get_syllabus_coverage"
            | "get_exam_readiness"
            | "list_explainers"
            | "list_recently_deleted"
            | "get_explainer"
            | "list_concept_graph"
            | "list_retrievability"
            | "weakest_prerequisite"
            | "search_library"
            | "list_due_flashcards"
            | "pre_exam_sprint"
            | "list_practice_candidates"
            | "list_open_misconceptions"
            | "forge_trap_exam"
            | "get_study_stats"
            | "get_study_digest"
            | "list_conversations"
            | "list_messages"
            | "list_attachments"
            | "get_source_work"
            | "list_explainer_sources"
            | "cast_status"
            | "cast_sight_status"
            | "cast_speech_status"
    )
}

/// Returns `true` if `cmd` is allowed while Kiosk Mode is active (i.e. it belongs to
/// [`CapabilityScope::TutorLive`], such as read-only study queries, `stage_rpc`, and `sheet_*`).
pub fn is_allowed_in_kiosk(cmd: &str) -> bool {
    command_scope(cmd).allows_in_kiosk()
}

fn non_empty_os(val: Option<&OsStr>) -> Option<&OsStr> {
    val.filter(|v| !v.is_empty())
}

#[cfg(any(target_os = "macos", test))]
fn macos_data_dir(home: Option<&OsStr>) -> Option<PathBuf> {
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

/// Returns the platform-default Didactum data directory without adding external dependencies:
/// - macOS: `~/Library/Application Support/didactum`
/// - Linux/other Unix: `$XDG_DATA_HOME/didactum` (if absolute) or `~/.local/share/didactum`
/// - Windows: `%APPDATA%\didactum`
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

/// Default discovery path `<default_data_dir>/mcp-control.json`.
pub fn default_control_file_path() -> Option<PathBuf> {
    default_data_dir().map(|d| d.join(CONTROL_FILENAME))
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
        assert_eq!(DATA_DIR_NAME, "didactum");
        assert_eq!(CONTROL_FILENAME, "mcp-control.json");
        assert_eq!(CONTROL_SOCK_NAME, "control.sock");
        assert_eq!(DEFAULT_LOOPBACK_HOST, "127.0.0.1");
    }

    #[test]
    fn control_file_record_round_trips_json() {
        let rec = ControlFileRecord {
            url: "http://127.0.0.1:41234".to_string(),
            token: "a".repeat(64),
            pid: 4242,
            version: "1.0.0".to_string(),
            mode: "desktop".to_string(),
        };
        let encoded = serde_json::to_string(&rec).unwrap();
        let decoded: ControlFileRecord = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, rec);
    }

    #[test]
    fn validate_loopback_url_accepts_canonical_loopback_hosts() {
        assert_eq!(
            validate_loopback_url("http://127.0.0.1:1").unwrap(),
            "http://127.0.0.1:1"
        );
        assert_eq!(
            validate_loopback_url("http://127.0.0.1:65535").unwrap(),
            "http://127.0.0.1:65535"
        );
        assert_eq!(
            validate_loopback_url("http://127.0.0.1:18420/").unwrap(),
            "http://127.0.0.1:18420"
        );
        assert_eq!(
            validate_loopback_url("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert_eq!(
            validate_loopback_url("HTTP://LocalHost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert_eq!(
            validate_loopback_url("http://[::1]:9000").unwrap(),
            "http://[::1]:9000"
        );
        assert_eq!(
            validate_loopback_url("  http://[::1]:9000/  ").unwrap(),
            "http://[::1]:9000"
        );
    }

    #[test]
    fn validate_loopback_url_rejects_unsafe_or_non_loopback_urls() {
        let bad = [
            "",
            "   ",
            "https://127.0.0.1:8080",
            "ws://127.0.0.1:8080",
            "file:///etc/passwd",
            "127.0.0.1:8080",
            "http://user@127.0.0.1:8080",
            "http://user:pass@localhost:8080",
            "http://127.0.0.1@evil.com:8080",
            "http://127.0.0.1:8080?token=leak",
            "http://127.0.0.1:8080/#frag",
            "http://127.0.0.1:8080#frag",
            "http://127.0.0.1:8080/mcp/state",
            "http://127.0.0.1:8080//evil.com",
            "http://127.0.0.1\\@evil.com:8080",
            "http://127.0.0.1:0",
            "http://127.0.0.1:08080",
            "http://127.0.0.1:+8080",
            "http://127.0.0.1:65536",
            "http://127.0.0.1",
            "http://localhost",
            "http://[::1]",
            "http://::1:8080",
            "http://[::1:8080",
            "http://0.0.0.0:8080",
            "http://127.0.0.2:8080",
            "http://198.51.100.10:8080",
            "http://example.com:8080",
            "http://localhost.evil.com:8080",
            "http://[::]:8080",
            "http://[::ffff:127.0.0.1]:8080",
            "http://127.0.0.1:8080\r\nX-Injected: 1",
        ];
        for raw in bad {
            assert!(
                validate_loopback_url(raw).is_err(),
                "expected rejection for '{raw}'"
            );
        }
    }

    #[test]
    fn capability_scope_and_kiosk_policy_categorize_commands() {
        // TutorLive: allowed in kiosk
        for cmd in [
            "stage_rpc",
            "sheet_read",
            "sheet_append",
            "sheet_draw",
            "sheet_query",
            "search_library",
            "list_due_flashcards",
            "list_open_misconceptions",
            "get_explainer",
            "kiosk_status",
            "get_app_info",
        ] {
            assert_eq!(command_scope(cmd), CapabilityScope::TutorLive, "{cmd}");
            assert!(is_allowed_in_kiosk(cmd), "should allow {cmd} in kiosk");
        }

        // KioskAdmin: never allowed in kiosk
        for cmd in [
            "kiosk_set_password",
            "kiosk_set_auto_enter",
            "kiosk_enable",
            "kiosk_disable",
        ] {
            assert_eq!(command_scope(cmd), CapabilityScope::KioskAdmin, "{cmd}");
            assert!(!is_allowed_in_kiosk(cmd), "must block {cmd} in kiosk");
        }

        // AppControl (and malformed / unknown commands): fail-closed in kiosk
        for cmd in [
            "update_settings",
            "profiles_delete",
            "delete_explainer",
            "purge_explainer",
            "omlx_install",
            "app_update_apply",
            "sheet_",
            "sheet_../escape",
            "sheet_UPPER",
            "",
            "unknown_command",
        ] {
            assert_eq!(command_scope(cmd), CapabilityScope::AppControl, "{cmd}");
            assert!(!is_allowed_in_kiosk(cmd), "must block {cmd} in kiosk");
        }
    }

    #[test]
    fn data_dir_helpers_use_didactum_not_bundle_id() {
        let mac = macos_data_dir(Some(OsStr::new("/home/example"))).unwrap();
        assert_eq!(
            mac,
            PathBuf::from("/home/example/Library/Application Support/didactum")
        );
        assert_eq!(macos_data_dir(None), None);
        assert_eq!(macos_data_dir(Some(OsStr::new(""))), None);

        let xdg_custom = xdg_data_dir(
            Some(OsStr::new("/var/lib/study")),
            Some(OsStr::new("/home/ada")),
        )
        .unwrap();
        assert_eq!(xdg_custom, PathBuf::from("/var/lib/study/didactum"));

        // Relative XDG_DATA_HOME is ignored per XDG spec, falling back to $HOME/.local/share.
        let xdg_rel = xdg_data_dir(
            Some(OsStr::new("relative/path")),
            Some(OsStr::new("/home/ada")),
        )
        .unwrap();
        assert_eq!(xdg_rel, PathBuf::from("/home/ada/.local/share/didactum"));

        let xdg_fallback = xdg_data_dir(None, Some(OsStr::new("/home/ada"))).unwrap();
        assert_eq!(
            xdg_fallback,
            PathBuf::from("/home/ada/.local/share/didactum")
        );

        let win = windows_data_dir(Some(OsStr::new("C:\\Users\\ada\\AppData\\Roaming"))).unwrap();
        assert_eq!(
            win,
            PathBuf::from("C:\\Users\\ada\\AppData\\Roaming").join("didactum")
        );
    }
}
