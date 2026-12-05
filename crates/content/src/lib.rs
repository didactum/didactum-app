include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

pub mod error;
mod fsat;
pub mod html;
pub mod range;
pub mod server;
pub mod showing;
pub mod store;

pub use error::ContentError;
pub use store::{content_type_for_path, BlobStore, StoreSlot, StoredBlob, StoredFile};
pub use html::{
    build_bootstrap_tags, inject_html_bytes, should_inject_html, HtmlTagInjector, HELD_MOST,
};
pub use server::ContentServerHandle;
pub use showing::{Showing, ShowingRegistry};
pub use range::{
    accept_ranges_header, evaluate_range, if_range_matches, parse_range, RangeOutcome, RangeSpec,
};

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
