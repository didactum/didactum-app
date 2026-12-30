//! Unified pure-Rust `rmcp` MCP server for Didactum Living Sheet v1.
//!
//! Grounded directly in measured M0 results (`m0_eval.md` & `m0_carrier.md`):
//! - **T5 tool surface** (`express`, `find`, `look`, `read`, `record`) with NO-AIM `express`,
//!   1-round-trip unified `find`, default-on `resvg 0.51` PNG `look`, unconditionally
//!   spoiler-stripped `read`, and flat typed `record` with 1-line repair hints.
//! - **Scope-gated `app` control ops** physically omitted from `tools/list` in tutoring mode.
//! - **Zero-config `control.sock`** client & macOS `LOCAL_PEERTOKEN` (`audit_token_t`) +
//!   `SecCodeCopyGuestWithAttributes` + `SecCodeCheckValidity` peer authentication helper.
//! - **Full MCP Primitives**: resources, resource templates, `resources/subscribe`, prompts,
//!   `notifications/progress`, and `argstream` partial JSON preview compatibility.

pub mod argstream;
pub mod backend;
pub mod cli;
pub mod control_surface;
pub mod eyes;
#[cfg(feature = "http")]
pub mod http;
pub mod commands;
pub mod ipc;
pub mod pedagogy;
pub mod peer_auth;
pub mod playbooks;
pub mod primitives;
pub mod server;
pub mod spoilers;
pub mod tools;

pub use argstream::{parse_argstream_preview, ArgStreamPreview};
pub use backend::{
    ControlSockBackend, ExpressOutcome, InMemoryBackend, LearnerAtom, LookOutcome,
    ResourceUpdateEvent, SheetHostBackend, SheetSnapshot,
};
pub use cli::{usage, BackendMode, CliConfig, Transport};
pub use eyes::{
    analyze_visuals, base64_decode, base64_encode, render_filmstrip_png_b64,
    render_filmstrip_png_bytes, render_filmstrip_svg, wcag_contrast_ratio, VisualDiagnostics,
};
pub use ipc::{
    canonical_control_sock_path, canonical_data_dir, ControlRpcRequest, ControlRpcResponse,
    ControlSockClient, ControlSockListener, IpcError,
};
pub use pedagogy::{Tier2Context, UNIFIED_INSTRUCTIONS};
pub use peer_auth::{
    self_cdhash, verify_peer_socket, PeerAuthError, PeerAuthPolicy, VerifiedPeer,
};
pub use playbooks::{find_unified, CraftPlaybook, CRAFT_PLAYBOOKS};
pub use primitives::{
    get_prompt, list_prompts, render_sheet_preview_html, resource_templates, static_resources,
    SHEET_PREVIEW_URI,
};
pub use commands::{command_tools, STAGE_COMMAND_TOOL_NAMES};
pub use control_surface::{control_tools, SeeArgs, SEE_DESC};
pub use server::DidactumMcpServer;
pub use spoilers::{strip_spoilers, stripped, SPOILER_KEYS};
pub use tools::{
    tools, ExpressArgs, ExpressEdit, FindArgs, FlashcardInput, LookArgs, QuizQuestionInput,
    ReadArgs, ReadView, RecordArgs, RecordKind, T5_TOOL_NAMES,
};
