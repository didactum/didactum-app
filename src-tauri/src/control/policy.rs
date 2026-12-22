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
            Self::NeedsAllow => "Full control requires the learner to allow this peer in Didactum.",
            Self::Kiosk => "Kiosk Mode is active; only tutor reach is allowed.",
            Self::Declined => "The learner declined the control request.",
            Self::Held => "This action is held while an external agent controls Didactum.",
            Self::LearnerActive => "The learner is actively using Didactum right now.",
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

pub fn env_full_allowed(env: Option<&str>, data_dir: &Path, default_library: &Path) -> bool {
    env == Some("full") && !same_dir(data_dir, default_library)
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

pub fn same_dir(a: &Path, b: &Path) -> bool {
    canonical_or_literal(a) == canonical_or_literal(b)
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
        | "omlx_install"
        | "omlx_update"
        | "omlx_download_model"
        | "omlx_import_local_model"
        | "omlx_set_api_key"
        | "omlx_set_offline_mode"
        | "cast_start"
        | "cast_send_start"
        | "cast_share_lesson"
        | "cast_set_airplay_policy"
        | "cast_set_sight_enabled"
        | "phone_drop_start"
        | "share_app_via_airdrop"
        | "voice_dictation_start"
        | "open_privacy_settings" => true,
        "update_settings" => args
            .as_object()
            .is_some_and(|obj| obj.contains_key("offlineMode") || obj.contains_key("updateUrl")),
        _ => false,
    }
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

        assert!(!env_full_allowed(Some("full"), &default_lib, &default_lib));
        assert!(env_full_allowed(Some("full"), &throwaway_lib, &default_lib));
        assert!(!env_full_allowed(None, &throwaway_lib, &default_lib));
        assert!(!env_full_allowed(Some("tutor"), &throwaway_lib, &default_lib));

        let _ = std::fs::remove_dir_all(&base);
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
            "omlx_install",
            "omlx_update",
            "omlx_download_model",
            "omlx_import_local_model",
            "omlx_set_api_key",
            "omlx_set_offline_mode",
            "cast_start",
            "cast_send_start",
            "cast_share_lesson",
            "cast_set_airplay_policy",
            "cast_set_sight_enabled",
            "phone_drop_start",
            "share_app_via_airdrop",
            "voice_dictation_start",
            "open_privacy_settings",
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

        // update_settings is held only when offlineMode or updateUrl is present.
        assert!(refuses(true, "update_settings", &json!({ "offlineMode": false })));
        assert!(refuses(true, "update_settings", &json!({ "updateUrl": "https://example.com" })));
        assert!(!refuses(true, "update_settings", &json!({ "theme": "dark" })));
        assert!(!refuses(false, "update_settings", &json!({ "offlineMode": false })));

        // kiosk_enable is never held (S5).
        assert!(!refuses(true, "kiosk_enable", &json!({})));
    }

    #[test]
    fn test_same_dir_resolves_symlinks_and_parent_segments() {
        let base = std::env::temp_dir().join(format!(
            "didactum-samedir-test-{}",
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
            same_dir(&dotdot_path, &standin_real),
            "parent-segment path must equal stand-in real library"
        );
        assert!(
            !env_full_allowed(Some("full"), &dotdot_path, &standin_real),
            "DIDACTUM_CONTROL=full must be ignored through a '..' path to the real library"
        );

        // Symlink pointing to the stand-in real library.
        #[cfg(unix)]
        {
            let link_path = base.join("alias-library");
            std::os::unix::fs::symlink(&standin_real, &link_path).expect("create symlink");
            assert!(
                same_dir(&link_path, &standin_real),
                "symlink to real library must equal stand-in real library"
            );
            assert!(
                !env_full_allowed(Some("full"), &link_path, &standin_real),
                "DIDACTUM_CONTROL=full must be ignored through a symlink to the real library"
            );
        }

        // A genuinely separate throwaway folder is distinct and allowed.
        assert!(!same_dir(&other, &standin_real));
        assert!(env_full_allowed(Some("full"), &other, &standin_real));

        let _ = std::fs::remove_dir_all(&base);
    }
}
