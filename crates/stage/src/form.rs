//! The one trait a form of expression implements.
use crate::ir::{Finding, Ir, Op};
use serde::Serialize;

/// What the learner perceives. The agent picks across senses; a host without one hides its forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Senses(u8);

impl Senses {
    pub const VISUAL: Self = Self(1);
    pub const AUDIO: Self = Self(1 << 1);
    pub const MOTION: Self = Self(1 << 2);
    pub const HAPTIC: Self = Self(1 << 3);
    pub const INTERACTIVE: Self = Self(1 << 4);
    pub const ALL: Self = Self(0b1_1111);
    const NAMES: [&'static str; 5] = ["visual", "audio", "motion", "haptic", "interactive"];

    pub const fn and(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Every sense this form needs is one the host can deliver.
    pub const fn within(self, caps: Self) -> bool {
        self.0 & !caps.0 == 0
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .into_iter()
            .enumerate()
            .filter(move |(bit, _)| self.0 & (1 << bit) != 0)
            .map(|(_, name)| name)
    }
}

/// Which client engine draws a form's ops. Closed: a variant here is client code.
/// Structure, glyph, narration and accent ops (`Say`, `Pulse`, `Note`) are open to every form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RendererKind {
    Scene,
    Score,
    Field,
    Pulse,
    Kit,
}

/// Everything the agent and the registry know about a form. All `'static`: no allocation to list.
pub struct FormCard {
    /// `family.name`, equal to the file's path under `src/forms/`. The family is the prefix.
    pub id: &'static str,
    pub senses: Senses,
    pub renderer: RendererKind,
    /// One sentence that lets the agent choose this form over its neighbours.
    pub when_to_use: &'static str,
    /// Lowercase words in a learner's request that point here. Whole-word matched.
    pub keywords: &'static [&'static str],
    /// The grammar, compact enough to read once.
    pub syntax_hint: &'static str,
    /// A complete block that compiles clean. The registry guard compiles it on every build.
    pub example: &'static str,
}

impl FormCard {
    pub fn family(&self) -> &'static str {
        self.id.split_once('.').map_or(self.id, |(family, _)| family)
    }
}

/// One `@form name args` block as written.
pub struct Block<'a> {
    /// The frame id: the name after the form, or the form id when none was given.
    pub name: &'a str,
    /// The rest of the header line.
    pub args: &'a str,
    /// The body lines so far, newline-joined, each as the model wrote it.
    pub body: &'a str,
}

impl Block<'_> {
    /// Non-empty body lines with their 1-based number within the block.
    pub fn lines(&self) -> impl Iterator<Item = (u32, &str)> {
        self.body
            .lines()
            .enumerate()
            .map(|(n, l)| (n as u32 + 1, l.trim()))
            .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
    }
}

pub trait ExpressionForm: Sync + 'static {
    fn card(&self) -> &'static FormCard;

    /// Lower the block written so far to ops. Called again as each line arrives: it must be a pure
    /// function of `block`, and should give an op the same id for the same source line, so the
    /// kernel streams only what changed. Never fails: report bad lines through `ir.warn`/`ir.error`
    /// and keep going.
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir);

    /// Meaning the kernel cannot check: a service that selects nothing, an atom over valence, a
    /// loop that never closes. Overlap, clipping, contrast and timing are checked for every form.
    fn audit(&self, _block: &Block<'_>, _ops: &[Op], _out: &mut Vec<Finding>) {}
}
