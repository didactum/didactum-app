//! The stage core: pure functions over text and data. No I/O, no async, no threads, no clock,
//! so the same code runs in Didactum.app, in the standalone MCP server and as wasm in a view.
pub mod api;
pub mod argstream;
pub mod audit;
pub mod commands;
pub mod doc;
pub mod explainer;
pub mod eyes;
pub mod form;
pub mod interaction;
pub mod ir;
pub mod layout;
pub mod page;
pub mod registry;
pub mod script;
pub mod session;
pub mod tagstream;

pub use commands::{CommandError, CommandHistory, HistoryEntry, StageCommand};
pub use doc::{FormBlock, StageDoc};
pub use api::{primer, EditMode, LookMode, StageHost, StageRequest, StageResponse, Stages, PRIMER, TOOLS_JSON};
pub use argstream::{
    ArgMeta, ArgStream, ArgStreamError, ArgStreamErrorKind, ArgStreamEvent, ArgStreamPool,
    StreamEpoch,
};
pub use form::{Block, ExpressionForm, FormCard, RendererKind, Senses};
pub use interaction::{format_stage_interaction, format_stage_interactions, StageInteraction};
pub use ir::{AnchorSpan, Feel, Finding, Ir, KitTag, Layout, Op, Place, PulseKind, Rel, Severity, WireOp, IR_VERSION};
pub use layout::{LayoutState, PlacedRect, STAGE_SIZE};
pub use registry::{registry, Registry};
pub use session::{Session, StageDelta};
pub use tagstream::{Piece, Route, StageBlockDeduper, TagRouter};

/// Declares a form: the unit struct, its `FORM` static (what the build script collects) and
/// `card()`. The module still writes `compile_to_ir` (and `audit` when it has meaning to check).
#[macro_export]
macro_rules! form {
    ($ty:ident, $card:expr, $($body:tt)*) => {
        pub struct $ty;
        pub static FORM: $ty = $ty;
        static CARD: $crate::form::FormCard = $card;
        impl $crate::form::ExpressionForm for $ty {
            fn card(&self) -> &'static $crate::form::FormCard {
                &CARD
            }
            $($body)*
        }
    };
}
