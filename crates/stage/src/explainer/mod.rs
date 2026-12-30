//! Plain-words animated explainers: `show`, `connect`, `highlight`, `morph`, `together`,
//! `narrate`. [`parse()`] reads them, `lower` places and times them as a `render::motion` scene.
mod animate;
mod links;
mod lower;
mod parse;
mod script;
mod text;
mod words;

pub use lower::{lower, VIEW};
/// The camera a `camera` line or [`crate::StageCommand::SetCamera3D`] sets.
pub use render::motion::Camera3D as Camera;
pub use parse::parse;
pub use script::{Act, Diagnostic, Link, Node, NodeKind, Script, MAX_BEATS, MAX_LINKS, MAX_NODES};

/// The one page a model reads to write this language.
pub const EXPLAINER_SPEC: &str = include_str!("spec.md");
