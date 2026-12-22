include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use sha2::{Digest, Sha256};

pub mod error;
mod fsat;
pub mod html;
pub mod range;
pub mod server;
pub mod showing;
pub mod store;

pub use error::ContentError;
pub use html::{
    build_bootstrap_tags, inject_html_bytes, sanitize_runtime_version, should_inject_html,
    HtmlTagInjector, HELD_MOST,
};
pub use range::{
    accept_ranges_header, evaluate_range, if_range_matches, parse_range, RangeOutcome, RangeSpec,
};
pub use server::ContentServerHandle;
pub use showing::{AttachmentShowing, PageRenderer, Showing, ShowingRegistry};
pub use store::{
    content_type_for_path, BlobStore, ListedFile, PruneReport, StoreSlot, StoredBlob, StoredFile,
};

/// The study-kit files a page loads only when it needs them.
pub const LAZY_SIBLINGS: [&str; 5] = ["solve.js", "labs.js", "ask.js", "stage.js", "stage.css"];

/// Lazy siblings by file name.
pub type Siblings = BTreeMap<&'static str, Arc<Vec<u8>>>;

/// In-memory hot-swapped Study Kit & Sandbox runtime assets.
///
/// When installed via [`ContentServerHandle::set_runtime_override`], [`ContentServerHandle`]
/// and export helpers serve these bytes immediately without restarting the server or app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeAssetsOverride {
    pub runtime_js: Arc<Vec<u8>>,
    pub kit_js: Arc<Vec<u8>>,
    pub kit_css: Arc<Vec<u8>>,
    /// Only what the bundle carries: an older one has none, and the embedded copies serve.
    pub siblings: Siblings,
    pub version: String,
}

impl RuntimeAssetsOverride {
    /// Builds an override from raw bytes with an explicit version label.
    pub fn new(
        runtime_js: Vec<u8>,
        kit_js: Vec<u8>,
        kit_css: Vec<u8>,
        version: impl Into<String>,
    ) -> Self {
        Self {
            runtime_js: Arc::new(runtime_js),
            kit_js: Arc::new(kit_js),
            kit_css: Arc::new(kit_css),
            siblings: Siblings::new(),
            version: version.into(),
        }
    }

    pub fn with_siblings(mut self, siblings: Siblings) -> Self {
        self.siblings = siblings;
        self
    }

    /// Computes a deterministic 12-hex-character version tag over the runtime files.
    pub fn content_version(
        runtime_js: &[u8],
        kit_js: &[u8],
        kit_css: &[u8],
        siblings: &Siblings,
    ) -> String {
        let mut hasher = Sha256::new();
        hasher.update(runtime_js);
        hasher.update(kit_js);
        hasher.update(kit_css);
        for (name, bytes) in siblings {
            hasher.update(name.as_bytes());
            hasher.update(bytes.as_slice());
        }
        hex::encode(hasher.finalize())[..12].to_string()
    }
}

/// Shared atomic slot holding an optional live runtime override.
pub type RuntimeAssetsSlot = Arc<RwLock<Option<RuntimeAssetsOverride>>>;

pub fn new_runtime_override_slot() -> RuntimeAssetsSlot {
    Arc::new(RwLock::new(None))
}

pub fn read_runtime_override(slot: &RuntimeAssetsSlot) -> Option<RuntimeAssetsOverride> {
    slot.read().unwrap_or_else(PoisonError::into_inner).clone()
}

pub fn write_runtime_override(
    slot: &RuntimeAssetsSlot,
    override_assets: Option<RuntimeAssetsOverride>,
) {
    *slot.write().unwrap_or_else(PoisonError::into_inner) = override_assets;
}

pub fn assets_are_placeholder() -> bool {
    ASSETS_ARE_PLACEHOLDER
}

pub fn runtime_version() -> &'static str {
    RUNTIME_VERSION
}

pub fn embedded_runtime() -> (&'static str, &'static [u8]) {
    (RUNTIME_VERSION, RUNTIME_JS)
}

pub fn embedded_kit_js() -> &'static [u8] {
    KIT_JS
}

pub fn embedded_kit_css() -> &'static [u8] {
    KIT_CSS
}

/// Effective runtime version string: active override version (sanitized) or compiled-in version.
pub fn active_runtime_version(
    override_assets: Option<&RuntimeAssetsOverride>,
) -> Cow<'static, str> {
    match override_assets {
        Some(ov) => Cow::Owned(sanitize_runtime_version(&ov.version)),
        None => Cow::Borrowed(RUNTIME_VERSION),
    }
}

/// Effective bytes of a lazy sibling: the hot copy if the bundle carries one, otherwise the
/// embedded one. Empty when neither has it.
pub fn active_sibling<'a>(override_assets: Option<&'a RuntimeAssetsOverride>, name: &str) -> &'a [u8] {
    if let Some(hot) = override_assets.and_then(|ov| ov.siblings.get(name)) {
        return hot;
    }
    match name {
        "solve.js" => SOLVE_JS,
        "labs.js" => LABS_JS,
        "ask.js" => ASK_JS,
        "stage.js" => STAGE_JS,
        "stage.css" => STAGE_CSS,
        _ => &[],
    }
}

/// Effective `runtime.js` bytes: hot override if active, otherwise compiled-in embedded bytes.
pub fn active_runtime_js(override_assets: Option<&RuntimeAssetsOverride>) -> Cow<'static, [u8]> {
    match override_assets {
        Some(ov) => Cow::Owned((*ov.runtime_js).clone()),
        None => Cow::Borrowed(RUNTIME_JS),
    }
}

/// Effective `kit.js` bytes: hot override if active, otherwise compiled-in embedded bytes.
pub fn active_kit_js(override_assets: Option<&RuntimeAssetsOverride>) -> Cow<'static, [u8]> {
    match override_assets {
        Some(ov) => Cow::Owned((*ov.kit_js).clone()),
        None => Cow::Borrowed(KIT_JS),
    }
}

/// Effective `kit.css` bytes: hot override if active, otherwise compiled-in embedded bytes.
pub fn active_kit_css(override_assets: Option<&RuntimeAssetsOverride>) -> Cow<'static, [u8]> {
    match override_assets {
        Some(ov) => Cow::Owned((*ov.kit_css).clone()),
        None => Cow::Borrowed(KIT_CSS),
    }
}
