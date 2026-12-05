pub const PROTOCOL_VERSION: u32 = 2;
pub const STORE_KEY: &str = "_page";

/// Strict offline sandbox flags — no `allow-same-origin`, no popups escaping sandbox.
pub const SANDBOX_FLAGS: &str = "allow-scripts allow-forms allow-modals allow-downloads";

pub mod limits {
    pub const SLUG_MAX: usize = 80;
    pub const TITLE_MAX: usize = 160;
    pub const SUMMARY_MAX: usize = 600;
    pub const TAG_MAX: usize = 48;
    pub const TAGS_PER_EXPLAINER: usize = 20;
    pub const STATE_BYTES: usize = 512 * 1024;
    pub const STORE_KEYS: usize = 5_000;
    pub const STORE_VALUE_BYTES: usize = 32 * 1024;
    pub const FILE_BYTES: u64 = 128 * 1024 * 1024;
    pub const FILES_PER_EXPLAINER: usize = 128;
    pub const VERSION_BYTES: u64 = 256 * 1024 * 1024;
    pub const ATTACHMENT_BYTES: u64 = 64 * 1024 * 1024;
    pub const JSON_DEPTH: usize = 24;
    pub const JSON_KEYS: usize = 4_000;
    pub const MAX_TOOL_TURNS: usize = 8;
}

pub mod omlx_defaults {
    pub const DEFAULT_HOST: &str = "127.0.0.1";
    pub const DEFAULT_PORT: u16 = 18420;
    pub const DEFAULT_MAX_TOKENS: u32 = 24_576;
    pub const DEFAULT_TEMPERATURE: f32 = 0.6;
}
