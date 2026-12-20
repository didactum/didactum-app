//! In-memory registry of capability tokens for the explainers currently on screen.
//!
//! There is deliberately no idle expiry: this is a local desktop app and an explainer may
//! stay open for hours. A token dies when its explainer is revoked or the app exits.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use protocol::locale::{resolve_locale, Locale, DEFAULT_LOCALE};
use rand::RngCore;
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

/// A student's file currently open on screen. Its token reaches rendered page images only.
#[derive(Debug, Clone)]
pub struct AttachmentShowing {
    pub token: String,
    /// The blob store directory holding the file.
    pub blob_id: String,
    pub filename: String,
    /// The text of each page, in order.
    pub pages: Arc<Vec<String>>,
}

/// Turns a stored file (`filename`, bytes, page counted from 1) into one page image.
pub type PageRenderer = Arc<dyn Fn(&str, &[u8], u32) -> Option<Vec<u8>> + Send + Sync>;

/// Rendered pages kept at once: a few screens either side of the one being read.
const RENDERED_PAGES_KEPT: usize = 24;

type Rendered = Option<Arc<Vec<u8>>>;
type PageKey = (String, u32);

/// Rendered page images, newest last, and the renders under way. One render per page at a time:
/// a second asker for the same page waits for the first and takes its bytes.
#[derive(Default)]
struct RenderedPages {
    kept: VecDeque<(PageKey, Arc<Vec<u8>>)>,
    in_flight: HashMap<PageKey, Arc<OnceLock<Rendered>>>,
}

/// Showings kept at once; the least recently resolved one goes first.
pub const MAX_SHOWINGS: usize = 64;
/// Open files kept at once.
pub const MAX_ATTACHMENTS: usize = 32;

/// A map that drops its least recently used entry past `cap`. Reading or writing an entry makes it the
/// newest, so the showing in front of the learner is never the one evicted.
struct Lru<V> {
    cap: usize,
    tick: u64,
    map: HashMap<String, (u64, V)>,
}

impl<V> Lru<V> {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            tick: 0,
            map: HashMap::new(),
        }
    }

    fn next(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn insert(&mut self, key: String, value: V) {
        let tick = self.next();
        self.map.insert(key, (tick, value));
        while self.map.len() > self.cap {
            let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.map.remove(&oldest);
        }
    }

    fn get(&mut self, key: &str) -> Option<&V> {
        let tick = self.next();
        let entry = self.map.get_mut(key)?;
        entry.0 = tick;
        Some(&entry.1)
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        let tick = self.next();
        let entry = self.map.get_mut(key)?;
        entry.0 = tick;
        Some(&mut entry.1)
    }

    fn values(&self) -> impl Iterator<Item = &V> {
        self.map.values().map(|(_, v)| v)
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn clear(&mut self) {
        self.map.clear();
    }

    fn retain(&mut self, mut keep: impl FnMut(&V) -> bool) {
        self.map.retain(|_, (_, v)| keep(v));
    }
}

impl<V> Default for Lru<V> {
    fn default() -> Self {
        Self::new(usize::MAX)
    }
}

pub struct ShowingRegistry {
    showings: Mutex<Lru<Showing>>,
    /// The learner's language; every page load boots with it. `None` until set.
    locale: Mutex<Option<Locale>>,
    /// Keyed by blob id: reopening a file keeps its token.
    attachments: Mutex<Lru<AttachmentShowing>>,
    renderer: OnceLock<PageRenderer>,
    rendered: Mutex<RenderedPages>,
}

impl Default for ShowingRegistry {
    fn default() -> Self {
        Self::with_caps(MAX_SHOWINGS, MAX_ATTACHMENTS)
    }
}

impl std::fmt::Debug for ShowingRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShowingRegistry").finish_non_exhaustive()
    }
}

impl ShowingRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_caps(showings: usize, attachments: usize) -> Self {
        Self {
            showings: Mutex::new(Lru::new(showings)),
            locale: Mutex::default(),
            attachments: Mutex::new(Lru::new(attachments)),
            renderer: OnceLock::new(),
            rendered: Mutex::default(),
        }
    }

    /// Whether this token is still held (the app drops its own bookkeeping for evicted ones).
    pub fn is_live(&self, token: &str) -> bool {
        self.lock().map.contains_key(token)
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
        let showing = Showing {
            token: new_token(),
            explainer_id: explainer_id.into(),
            slug: slug.into(),
            version,
            theme: theme.into(),
            skin: skin.into(),
            state,
            store,
        };
        self.lock().insert(showing.token.clone(), showing.clone());
        showing
    }

    pub fn issue_attachment(
        &self,
        blob_id: &str,
        filename: &str,
        pages: Vec<String>,
    ) -> AttachmentShowing {
        let mut open = self.lock_attachments();
        let token = open
            .get(blob_id)
            .map_or_else(new_token, |shown| shown.token.clone());
        let shown = AttachmentShowing {
            token,
            blob_id: blob_id.to_string(),
            filename: filename.to_string(),
            pages: Arc::new(pages),
        };
        open.insert(blob_id.to_string(), shown.clone());
        shown
    }

    /// The open file stored under this blob id, if it has been shown.
    pub fn attachment(&self, blob_id: &str) -> Option<AttachmentShowing> {
        self.lock_attachments().get(blob_id).cloned()
    }

    pub fn resolve_attachment(&self, token: &str) -> Option<AttachmentShowing> {
        let mut open = self.lock_attachments();
        let key = open
            .values()
            .find(|shown| shown.token == token)?
            .blob_id
            .clone();
        open.get(&key).cloned()
    }

    /// Installs the page renderer; the first one stays.
    pub fn set_page_renderer(&self, renderer: PageRenderer) {
        let _ = self.renderer.set(renderer);
    }

    pub fn page_renderer(&self) -> Option<PageRenderer> {
        self.renderer.get().cloned()
    }

    /// One page image of an open file, from the cache when it was rendered before. `render` runs
    /// only on a miss, and only once per page however many askers arrive together.
    pub fn render_page(
        &self,
        blob_id: &str,
        page: u32,
        render: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<Arc<Vec<u8>>> {
        let key = (blob_id.to_string(), page);
        let cell = {
            let mut pages = self.rendered.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(at) = pages.kept.iter().position(|(k, _)| *k == key) {
                let hit = pages.kept.remove(at)?;
                let image = Arc::clone(&hit.1);
                pages.kept.push_back(hit);
                return Some(image);
            }
            Arc::clone(pages.in_flight.entry(key.clone()).or_default())
        };
        let image = cell.get_or_init(|| render().map(Arc::new)).clone();
        let mut pages = self.rendered.lock().unwrap_or_else(PoisonError::into_inner);
        if pages.in_flight.remove(&key).is_some() {
            if let Some(image) = &image {
                pages.kept.push_back((key, Arc::clone(image)));
                while pages.kept.len() > RENDERED_PAGES_KEPT {
                    pages.kept.pop_front();
                }
            }
        }
        image
    }

    /// Sets the language every explainer page boots with from now on (any tag or name).
    pub fn set_locale(&self, language: &str) {
        *self.locale.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(resolve_locale(language));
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
        showings.retain(|s| s.explainer_id != explainer_id);
        before - showings.len()
    }

    /// Revokes every token, for when the files behind them stop being the learner's.
    pub fn revoke_all(&self) -> usize {
        self.lock_attachments().clear();
        let mut showings = self.lock();
        let count = showings.len();
        showings.clear();
        count
    }

    fn lock_attachments(&self) -> MutexGuard<'_, Lru<AttachmentShowing>> {
        self.attachments
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn lock(&self) -> MutexGuard<'_, Lru<Showing>> {
        self.showings.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn new_token() -> String {
    let mut raw = [0u8; TOKEN_BYTES];
    rand::thread_rng().fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

#[cfg(test)]
mod lru_tests {
    use super::*;
    use serde_json::json;

    fn issue(reg: &ShowingRegistry, n: usize) -> Showing {
        reg.issue(
            format!("e{n}"),
            "s",
            1,
            "light",
            "classic",
            json!({}),
            json!({}),
        )
    }

    #[test]
    fn showings_are_bounded_and_the_one_in_use_survives() {
        let reg = ShowingRegistry::with_caps(3, 2);
        let open = issue(&reg, 0);
        for n in 1..10 {
            assert!(
                reg.resolve(&open.token).is_some(),
                "open showing evicted at {n}"
            );
            issue(&reg, n);
        }
        assert!(reg.resolve(&open.token).is_some());
        assert_eq!(reg.lock().len(), 3);
    }

    #[test]
    fn attachments_are_bounded_and_reopening_keeps_the_token() {
        let reg = ShowingRegistry::with_caps(3, 2);
        let first = reg.issue_attachment("a", "a.pdf", vec![]);
        reg.issue_attachment("b", "b.pdf", vec![]);
        assert_eq!(
            reg.issue_attachment("a", "a.pdf", vec![]).token,
            first.token
        );
        reg.issue_attachment("c", "c.pdf", vec![]);
        assert!(reg.attachment("a").is_some());
        assert!(reg.attachment("b").is_none());
        assert_eq!(reg.lock_attachments().len(), 2);
    }
}
