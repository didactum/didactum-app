//! App-owned control hub: decides each peer's level and enforces S1–S10.

pub mod native;
pub mod policy;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use protocol::ApiError;
use serde_json::Value;

pub use policy::{authorize, env_full_allowed, is_held, refuses, Level, Refusal, Verb};

#[derive(Debug, Clone)]
pub struct Grant {
    pub label: String,
    pub by_click: bool,
    pub last_call: Instant,
}

pub struct ControlHub {
    grants: Mutex<HashMap<[u8; 32], Grant>>,
    env_full: bool,
}

impl ControlHub {
    pub fn new(data_dir: &Path) -> Self {
        let default = dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(protocol::control::DATA_DIR_NAME);
        let env_full = env_full_allowed(
            std::env::var("DIDACTUM_CONTROL").ok().as_deref(),
            data_dir,
            &default,
        );
        Self {
            grants: Mutex::new(HashMap::new()),
            env_full,
        }
    }

    pub fn with_env_full(env_full: bool) -> Self {
        Self {
            grants: Mutex::new(HashMap::new()),
            env_full,
        }
    }

    pub fn env_full(&self) -> bool {
        self.env_full
    }

    pub fn active_grant_labels(&self) -> Vec<String> {
        self.grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|g| g.label.clone())
            .collect()
    }

    pub fn level(
        &self,
        peer: &[u8; 32],
        verb: Verb,
        kiosk_active: bool,
        reach_cap: Option<Level>,
    ) -> Result<Level, Refusal> {
        let mut grants = self.grants.lock().unwrap_or_else(PoisonError::into_inner);
        let has_grant = if let Some(grant) = grants.get_mut(peer) {
            grant.last_call = Instant::now();
            true
        } else {
            false
        };
        let granted = has_grant || self.env_full;
        let level = authorize(verb, granted, kiosk_active)?;
        match reach_cap {
            Some(Level::Tutor) if verb == Verb::Act => Err(Refusal::NeedsAllow),
            Some(Level::Tutor) => Ok(Level::Tutor),
            Some(Level::Full) | None => Ok(level),
        }
    }

    pub fn on_command(&self, cmd: &str, args: &Value) -> Result<(), ApiError> {
        let mut grants = self.grants.lock().unwrap_or_else(PoisonError::into_inner);
        let any_click_grant = grants.values().any(|g| g.by_click);
        if refuses(any_click_grant, cmd, args) {
            return Err(ApiError::bad_request("control_held"));
        }
        if matches!(cmd, "kiosk_enable" | "profiles_switch") {
            grants.retain(|_, g| !g.by_click);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn insert_click_grant(&self, peer: [u8; 32], label: impl Into<String>) {
        let mut grants = self.grants.lock().unwrap_or_else(PoisonError::into_inner);
        grants.insert(
            peer,
            Grant {
                label: label.into(),
                by_click: true,
                last_call: Instant::now(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hub_level_respects_reach_cap_and_kiosk_and_clears_click_grants() {
        let hub = ControlHub::with_env_full(false);
        let peer = [7u8; 32];

        // Ungranted peer: tutor reach for See, refused for Act.
        assert_eq!(hub.level(&peer, Verb::See, false, None), Ok(Level::Tutor));
        assert_eq!(
            hub.level(&peer, Verb::Act, false, None),
            Err(Refusal::NeedsAllow)
        );

        // Click grant unlocks Full control; reach_cap Tutor lowers it and blocks Act.
        hub.insert_click_grant(peer, "Claude Desktop");
        assert_eq!(hub.active_grant_labels(), vec!["Claude Desktop".to_string()]);
        assert_eq!(hub.level(&peer, Verb::See, false, None), Ok(Level::Full));
        assert_eq!(
            hub.level(&peer, Verb::See, false, Some(Level::Tutor)),
            Ok(Level::Tutor)
        );
        assert_eq!(
            hub.level(&peer, Verb::Act, false, Some(Level::Tutor)),
            Err(Refusal::NeedsAllow)
        );
        assert_eq!(hub.level(&peer, Verb::Act, false, None), Ok(Level::Full));

        // Held command refused while click-grant is live.
        let err = hub
            .on_command("purge_explainer", &json!({}))
            .expect_err("held command must be refused");
        assert_eq!(err.message, "control_held");

        // kiosk_enable is never held and clears click grants.
        hub.on_command("kiosk_enable", &json!({}))
            .expect("kiosk_enable must succeed and clear click grants");
        assert!(hub.active_grant_labels().is_empty());
        assert_eq!(
            hub.level(&peer, Verb::Act, false, None),
            Err(Refusal::NeedsAllow)
        );

        // profiles_switch also clears click grants.
        hub.insert_click_grant(peer, "Claude Code");
        hub.on_command("profiles_switch", &json!({}))
            .expect("profiles_switch must succeed and clear click grants");
        assert!(hub.active_grant_labels().is_empty());
    }
}
