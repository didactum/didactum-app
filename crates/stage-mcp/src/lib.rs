//! Standalone pure-Rust O(1) 3-tool MCP server for Didactum Stage.
//!
//! Kept in its own Cargo workspace (`crates/stage-mcp`) so `rmcp`, `hyper`, and optional `resvg`
//! features never unify into `Didactum.app`.

pub mod attach;
pub mod cli;
pub mod eyes;
#[cfg(feature = "http")]
pub mod http;
pub mod server;
pub mod view;

pub use attach::{validate_loopback_url, AttachClient, AttachError, ControlFileRecord, LoopbackEndpoint};
pub use cli::{AttachMode, CliConfig, Transport};
pub use server::{StageMcpServer, StageShowOutput};
pub use view::{render_live_html, LIVE_STAGE_URI};
