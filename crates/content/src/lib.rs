include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

use std::borrow::Cow;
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
pub use store::{
    content_type_for_path, BlobStore, ListedFile, PruneReport, StoreSlot, StoredBlob, StoredFile,
};
pub use html::{
    build_bootstrap_tags, inject_html_bytes, sanitize_runtime_version, should_inject_html,
    HtmlTagInjector, HELD_MOST,
};
pub use server::ContentServerHandle;
pub use showing::{AttachmentShowing, PageRenderer, Showing, ShowingRegistry};
pub use range::{
    accept_ranges_header, evaluate_range, if_range_matches, parse_range, RangeOutcome, RangeSpec,
};

/// In-memory hot-swapped Study Kit & Sandbox runtime assets.
///
/// When installed via [`ContentServerHandle::set_runtime_override`], [`ContentServerHandle`]
/// and export helpers serve these bytes immediately without restarting the server or app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeAssetsOverride {
    pub runtime_js: Arc<Vec<u8>>,
    pub kit_js: Arc<Vec<u8>>,
    pub kit_css: Arc<Vec<u8>>,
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
            version: version.into(),
        }
    }

    /// Computes a deterministic 12-hex-character version tag over the three runtime files.
    pub fn content_version(runtime_js: &[u8], kit_js: &[u8], kit_css: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(runtime_js);
        hasher.update(kit_js);
        hasher.update(kit_css);
        hex::encode(hasher.finalize())[..12].to_string()
    }
}

/// Shared atomic slot holding an optional live runtime override.
pub type RuntimeAssetsSlot = Arc<RwLock<Option<RuntimeAssetsOverride>>>;

pub fn new_runtime_override_slot() -> RuntimeAssetsSlot {
    Arc::new(RwLock::new(None))
}

pub fn read_runtime_override(slot: &RuntimeAssetsSlot) -> Option<RuntimeAssetsOverride> {
    slot.read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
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
pub fn active_runtime_version(override_assets: Option<&RuntimeAssetsOverride>) -> Cow<'static, str> {
    match override_assets {
        Some(ov) => Cow::Owned(sanitize_runtime_version(&ov.version)),
        None => Cow::Borrowed(RUNTIME_VERSION),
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
