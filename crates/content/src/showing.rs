//! In-memory registry of capability tokens for the explainers currently on screen.
//!
//! There is deliberately no idle expiry: this is a local desktop app and an explainer may
//! stay open for hours. A token dies when its explainer is revoked or the app exits.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use protocol::locale::{resolve_locale, Locale, DEFAULT_LOCALE};
use serde_json::Value;

const TOKEN_BYTES: usize = 24;

#[derive(Debug, Clone, PartialEq)]
pub struct Showing {
    pub token: String,
    pub explainer_id: String,
    pub slug: String,
    pub version: i64,
    pub theme: String,
    pub skin: String,
    pub state: Value,
    pub store: Value,
}

#[derive(Debug, Default)]
pub struct ShowingRegistry {
    showings: Mutex<HashMap<String, Showing>>,
    /// The learner's language; every page load boots with it. `None` until set.
    locale: Mutex<Option<Locale>>,
}

impl ShowingRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn issue(
        &self,
        explainer_id: impl Into<String>,
        slug: impl Into<String>,
        version: i64,
        theme: impl Into<String>,
        skin: impl Into<String>,
        state: Value,
        store: Value,
    ) -> Showing {
        let mut raw = [0u8; TOKEN_BYTES];
        rand::thread_rng().fill_bytes(&mut raw);
        let showing = Showing {
            token: URL_SAFE_NO_PAD.encode(raw),
            explainer_id: explainer_id.into(),
            slug: slug.into(),
            version,
            theme: theme.into(),
            skin: skin.into(),
            state,
            store,
        };
        self.lock()
            .insert(showing.token.clone(), showing.clone());
        showing
    }

    /// Sets the language every explainer page boots with from now on (any tag or name).
    pub fn set_locale(&self, language: &str) {
        *self.locale.lock().unwrap_or_else(PoisonError::into_inner) = Some(resolve_locale(language));
    }

    /// The language pages boot with: the learner's, else English.
    pub fn locale(&self) -> Locale {
        self.locale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap_or(DEFAULT_LOCALE)
    }

    pub fn resolve(&self, token: &str) -> Option<Showing> {
        self.lock().get(token).cloned()
    }

    /// Replaces what the next load of this showing boots with. False for an unknown token.
    pub fn update_bootstrap(
        &self,
        token: &str,
        version: i64,
        theme: impl Into<String>,
        skin: impl Into<String>,
        state: Value,
        store: Value,
    ) -> bool {
        let mut showings = self.lock();
        let Some(showing) = showings.get_mut(token) else {
            return false;
        };
        showing.version = version;
        showing.theme = theme.into();
        showing.skin = skin.into();
        showing.state = state;
        showing.store = store;
        true
    }

    /// Revokes every token of an explainer and returns how many there were.
    pub fn revoke_explainer(&self, explainer_id: &str) -> usize {
        let mut showings = self.lock();
        let before = showings.len();
        showings.retain(|_, s| s.explainer_id != explainer_id);
        before - showings.len()
    }

    /// Revokes every token, for when the files behind them stop being the learner's.
    pub fn revoke_all(&self) -> usize {
        let mut showings = self.lock();
        let count = showings.len();
        showings.clear();
        count
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Showing>> {
        self.showings.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
