//! What a parsed explainer is: the things shown, the arrows between them and the beats.
use render::motion::{Camera3D, Flow, Prim3D, Zone};

pub const MAX_NODES: usize = 24;
pub const MAX_LINKS: usize = 24;
pub const MAX_BEATS: usize = 40;

#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Box,
    Badge,
    Circle,
    Text,
    Equation,
    Arrow,
    Solid(Prim3D),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub line: u32,
    pub id: String,
    pub kind: NodeKind,
    pub label: String,
    pub zone: Zone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub line: u32,
    pub from: usize,
    pub to: usize,
    pub label: String,
}

/// One thing that happens. Indices are into [`Script::nodes`] and [`Script::links`].
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Show(usize),
    Connect(usize),
    Highlight(usize),
    Relabel(usize, String),
    Become(usize, usize),
    Hide(usize),
    Narrate(String),
    Pause(f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub line: u32,
    pub message: String,
}

/// A parsed explainer. Each entry of `beats` happens at once.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Script {
    pub title: Option<String>,
    pub flow: Flow,
    pub camera: Camera3D,
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    pub beats: Vec<Vec<(u32, Act)>>,
    pub diagnostics: Vec<Diagnostic>,
}
