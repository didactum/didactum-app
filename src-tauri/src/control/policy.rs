//! Pure authorization policy for the Didactum local control surface (S1–S10).

use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Tutor,
    Full,
}

impl Level {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tutor => "tutor",
            Self::Full => "full",
        }
    }

    pub const fn state_label(self) -> &'static str {
        match self {
            Self::Tutor => "tutor reach",
            Self::Full => "full control",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verb {
    See,
    Show,
    Wait,
    Act,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    NeedsAllow,
    Kiosk,
    Declined,
    Held,
    LearnerActive,
}

impl Refusal {
    pub const fn code(self) -> &'static str {
        match self {
            Self::NeedsAllow => "NeedsAllow",
            Self::Kiosk => "Kiosk",
            Self::Declined => "Declined",
            Self::Held => "Held",
            Self::LearnerActive => "LearnerActive",
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::NeedsAllow => concat!("Full control requires the learner to allow this peer in ", protocol::brand_display!(), "."),
            Self::Kiosk => "Kiosk Mode is active; only tutor reach is allowed.",
            Self::Declined => "The learner declined the control request.",
            Self::Held => concat!("This action is held while an external agent controls ", protocol::brand_display!(), "."),
            Self::LearnerActive => concat!("The learner is actively using ", protocol::brand_display!(), " right now."),
        }
    }
}

pub fn authorize(verb: Verb, granted: bool, kiosk_active: bool) -> Result<Level, Refusal> {
    if kiosk_active {
        return if verb == Verb::Act {
            Err(Refusal::Kiosk)
        } else {
            Ok(Level::Tutor)
        };
    }
    match (verb, granted) {
        (Verb::Act, false) => Err(Refusal::NeedsAllow),
        (_, true) => Ok(Level::Full),
        (_, false) => Ok(Level::Tutor),
    }
}

/// `DIDACTUM_CONTROL=full` is for throwaway libraries: refused for a data folder that is, holds or
/// sits inside any of `libraries`.
pub fn env_full_allowed(env: Option<&str>, data_dir: &Path, libraries: &[PathBuf]) -> bool {
    env == Some("full") && !libraries.iter().any(|library| overlaps(data_dir, library))
}

/// Every folder that may be the learner's real library: the `$HOME` default and, on macOS, the one
/// under the account's own home, which a rewritten `$HOME` does not move.
pub fn real_libraries(home_default: PathBuf) -> Vec<PathBuf> {
    #[allow(unused_mut)]
    let mut libraries = vec![home_default];
    #[cfg(target_os = "macos")]
    libraries.extend(passwd_home().and_then(|home| {
        protocol::control::macos_data_dir(Some(home.as_os_str()))
    }));
    libraries
}

/// The home folder `getpwuid` records for this user.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn passwd_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: every pointer is valid for the call, and `entry` is read only once `found` is set.
    unsafe {
        let rc = libc::getpwuid_r(
            libc::getuid(),
            entry.as_mut_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        );
        if rc != 0 || found.is_null() || (*found).pw_dir.is_null() {
            return None;
        }
        let dir = std::ffi::CStr::from_ptr((*found).pw_dir);
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
    }
}

pub fn refuses(any_click_grant: bool, cmd: &str, args: &Value) -> bool {
    any_click_grant && is_held(cmd, args)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonical_or_literal(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let normalized = normalize_lexical(path);
    if let Ok(canon) = std::fs::canonicalize(&normalized) {
        return canon;
    }
    let mut missing = Vec::new();
    let mut cur = normalized.as_path();
    while let Some(name) = cur.file_name() {
        missing.push(name.to_os_string());
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                if let Ok(mut base) = std::fs::canonicalize(parent) {
                    for part in missing.into_iter().rev() {
                        base.push(part);
                    }
                    return base;
                }
                cur = parent;
            }
            _ => break,
        }
    }
    normalized
}

/// True if either folder is the other or holds it.
pub fn overlaps(a: &Path, b: &Path) -> bool {
    let (a, b) = (canonical_or_literal(a), canonical_or_literal(b));
    holds(&a, &b) || holds(&b, &a)
}

fn holds(outer: &Path, inner: &Path) -> bool {
    inner
        .ancestors()
        .any(|dir| dir == outer || same_file(dir, outer))
}

/// Device and inode, so letter case and firmlinks cannot make one folder look like two.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!(
            (std::fs::metadata(a), std::fs::metadata(b)),
            (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino()
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

pub fn is_held(cmd: &str, args: &Value) -> bool {
    match cmd {
        "purge_explainer"
        | "purge_conversation"
        | "profiles_delete"
        | "profile_archive_merge"
        | "profile_archive_export"
        | "profile_sync_folder"
        | "syllabus_delete"
        | "cast_clear_snapshots"
        | "cast_reset_trusted_devices"
        | "kiosk_set_password"
        | "kiosk_set_auto_enter"
        | "kiosk_disable"
        | "app_update_stage"
        | "app_update_apply"
        | "app_update_open_installer"
        | "app_update_set_source"
        | "app_update_set_channel"
        | "app_update_resume"
        | "local_engine_install"
        | "local_engine_update"
        | "local_engine_download_model"
        | "local_engine_cancel_download"
        | "local_engine_pause_download"
        | "local_engine_delete_model"
        | "local_engine_delete_all_models"
        | "local_engine_import_local_model"
        | "local_engine_set_api_key"
        | "local_engine_set_offline_mode"
        | "cast_start"
        | "cast_send_start"
        | "cast_share_lesson"
        | "cast_set_airplay_policy"
        | "cast_set_sight_enabled"
        | "phone_drop_start"
        | "share_app_via_airdrop"
        | "voice_dictation_start"
        | "open_privacy_settings"
        // These rewrite other apps' settings, or change what was paid for.
        | "agents_enroll"
        // The person's own files stay between them and the app.
        | "tasks_pick_folder"
        | "tasks_list"
        | "tasks_read"
        | "tasks_run"
        | "tasks_apply"
        | "tasks_undo"
        | "agents_disenroll"
        | "license_activate"
        | "license_recover"
        | "license_deactivate"
        | "license_unlink" => true,
        // These change what leaves this Mac, or who it answers to.
        "update_settings" => has_any(
            args,
            &["offlineMode", "updateUrl", "kioskAllowAirdrop", "telemetryEnabled"],
        ),
        // Choosing a model stays free; pointing the tutor at another server does not.
        "set_inference_selection" => has_any(args, &["customUrl", "customApiKey"]),
        _ => false,
    }
}

fn has_any(args: &Value, keys: &[&str]) -> bool {
    args.as_object()
        .is_some_and(|obj| keys.iter().any(|key| obj.contains_key(*key)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_ungranted_peer_cannot_act() {
        assert_eq!(authorize(Verb::Act, false, false), Err(Refusal::NeedsAllow));
        assert_eq!(authorize(Verb::See, false, false), Ok(Level::Tutor));
        assert_eq!(authorize(Verb::Show, false, false), Ok(Level::Tutor));
        assert_eq!(authorize(Verb::Wait, false, false), Ok(Level::Tutor));
        assert_eq!(authorize(Verb::Act, true, false), Ok(Level::Full));
        assert_eq!(authorize(Verb::See, true, false), Ok(Level::Full));
    }

    #[test]
    fn test_kiosk_always_wins() {
        assert_eq!(authorize(Verb::Act, true, true), Err(Refusal::Kiosk));
        assert_eq!(authorize(Verb::Act, false, true), Err(Refusal::Kiosk));
        assert_eq!(authorize(Verb::See, true, true), Ok(Level::Tutor));
        assert_eq!(authorize(Verb::Show, true, true), Ok(Level::Tutor));
        assert_eq!(authorize(Verb::Wait, true, true), Ok(Level::Tutor));
    }

    #[test]
    fn test_real_library_ignores_env_grant() {
        let base = std::env::temp_dir().join(format!(
            "didactum-policy-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let default_lib = base.join("didactum");
        let throwaway_lib = base.join("throwaway");
        std::fs::create_dir_all(&default_lib).expect("create default dir");
        std::fs::create_dir_all(&throwaway_lib).expect("create throwaway dir");

        let libraries = [default_lib.clone()];
        assert!(!env_full_allowed(Some("full"), &default_lib, &libraries));
        assert!(env_full_allowed(Some("full"), &throwaway_lib, &libraries));
        assert!(!env_full_allowed(None, &throwaway_lib, &libraries));
        assert!(!env_full_allowed(Some("tutor"), &throwaway_lib, &libraries));
        // A folder holding the library, or inside it, reaches it just the same.
        assert!(!env_full_allowed(Some("full"), &base, &libraries));
        assert!(!env_full_allowed(Some("full"), &default_lib.join("new"), &libraries));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_throwaway_home_does_not_unlock_the_real_library() {
        let home = std::env::temp_dir().join("didactum-policy-throwaway-home");
        let library = |home: &Path| {
            protocol::control::macos_data_dir(Some(home.as_os_str())).expect("library path")
        };
        // What the app sees as its default with `$HOME` pointed at a throwaway folder.
        let libraries = real_libraries(library(&home));
        let real = library(&passwd_home().expect("passwd home"));
        assert!(!env_full_allowed(Some("full"), &real, &libraries));
        assert!(env_full_allowed(Some("full"), &home.join("data"), &libraries));
    }

    #[test]
    fn test_held_commands_refused_while_agent_controls() {
        let held = [
            "purge_explainer",
            "purge_conversation",
            "profiles_delete",
            "profile_archive_merge",
            "profile_archive_export",
            "profile_sync_folder",
            "syllabus_delete",
            "cast_clear_snapshots",
            "cast_reset_trusted_devices",
            "kiosk_set_password",
            "kiosk_set_auto_enter",
            "kiosk_disable",
            "app_update_stage",
            "app_update_apply",
            "app_update_open_installer",
            "app_update_set_source",
            "app_update_set_channel",
            "app_update_resume",
            "local_engine_install",
            "local_engine_update",
            "local_engine_download_model",
            "local_engine_cancel_download",
            "local_engine_pause_download",
            "local_engine_delete_model",
            "local_engine_delete_all_models",
            "local_engine_import_local_model",
            "local_engine_set_api_key",
            "local_engine_set_offline_mode",
            "cast_start",
            "cast_send_start",
            "cast_share_lesson",
            "cast_set_airplay_policy",
            "cast_set_sight_enabled",
            "phone_drop_start",
            "share_app_via_airdrop",
            "voice_dictation_start",
            "open_privacy_settings",
            "agents_enroll",
            "tasks_pick_folder",
            "tasks_list",
            "tasks_read",
            "tasks_run",
            "tasks_apply",
            "tasks_undo",
            "agents_disenroll",
            "license_activate",
            "license_recover",
            "license_deactivate",
            "license_unlink",
        ];

        for cmd in held {
            assert!(
                refuses(true, cmd, &json!({})),
                "expected {cmd} to be refused while a click-grant is live"
            );
            assert!(
                !refuses(false, cmd, &json!({})),
                "expected {cmd} to be allowed with no click-grant"
            );
        }

        // Settings and model choice are held only for the keys that reach outside this Mac.
        for (cmd, args, held) in [
            ("update_settings", json!({ "offlineMode": false }), true),
            ("update_settings", json!({ "updateUrl": "https://example.com" }), true),
            ("update_settings", json!({ "kioskAllowAirdrop": true }), true),
            ("update_settings", json!({ "telemetryEnabled": true }), true),
            ("update_settings", json!({ "theme": "dark" }), false),
            ("set_inference_selection", json!({ "provider": "custom", "customUrl": "http://x" }), true),
            ("set_inference_selection", json!({ "provider": "custom", "customApiKey": null }), true),
            ("set_inference_selection", json!({ "provider": "claude", "claudeModel": "m" }), false),
        ] {
            assert_eq!(refuses(true, cmd, &args), held, "{cmd} {args}");
            assert!(!refuses(false, cmd, &args), "{cmd} is free with no click-grant");
        }

        // kiosk_enable is never held (S5).
        assert!(!refuses(true, "kiosk_enable", &json!({})));
    }

    #[test]
    fn test_overlaps_resolves_symlinks_and_parent_segments() {
        let base = std::env::temp_dir().join(format!(
            "didactum-overlaps-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let standin_real = base.join("standin-library");
        let sibling = base.join("nested");
        let other = base.join("throwaway-library");
        std::fs::create_dir_all(&standin_real).expect("create standin library");
        std::fs::create_dir_all(&sibling).expect("create nested dir");
        std::fs::create_dir_all(&other).expect("create throwaway dir");

        // `..` path resolving back to the stand-in real library.
        let dotdot_path = sibling.join("..").join("standin-library");
        assert!(
            overlaps(&dotdot_path, &standin_real),
            "parent-segment path must equal stand-in real library"
        );
        assert!(
            !env_full_allowed(Some("full"), &dotdot_path, std::slice::from_ref(&standin_real)),
            "DIDACTUM_CONTROL=full must be ignored through a '..' path to the real library"
        );

        // Symlink pointing to the stand-in real library.
        #[cfg(unix)]
        {
            let link_path = base.join("alias-library");
            std::os::unix::fs::symlink(&standin_real, &link_path).expect("create symlink");
            assert!(
                overlaps(&link_path, &standin_real),
                "symlink to real library must equal stand-in real library"
            );
            assert!(
                !env_full_allowed(Some("full"), &link_path, std::slice::from_ref(&standin_real)),
                "DIDACTUM_CONTROL=full must be ignored through a symlink to the real library"
            );
        }

        // A genuinely separate throwaway folder is distinct and allowed.
        assert!(!overlaps(&other, &standin_real));
        assert!(env_full_allowed(Some("full"), &other, std::slice::from_ref(&standin_real)));

        let _ = std::fs::remove_dir_all(&base);
    }
}
