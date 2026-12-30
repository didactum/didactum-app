//! A stage script as an ordered list of forms: what a typed command edits. Reading it follows
//! the rules `Session` draws by, and writing it back out reads as the same list again.
use crate::registry::{registry, DEFAULT_FORM};
use crate::session::{form_accepts_line, overlay_verb_kind, OverlayVerb};
use serde::{Deserialize, Serialize};

/// One `@form` block, or a run of bare board lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormBlock {
    pub id: String,
    pub form: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub args: String,
    /// The body lines, newline-joined.
    #[serde(default)]
    pub source: String,
    /// Board lines written without an `@board` header.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bare: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageDoc {
    pub forms: Vec<FormBlock>,
}

#[derive(Default)]
struct Reader {
    doc: StageDoc,
    /// The block or bare run that further lines join.
    open: Option<usize>,
    /// The open form block has no line yet. A blank first line is a line too.
    fresh: bool,
    /// The id `@end ID` gave the next bare run.
    named: Option<String>,
    /// How many unnamed blocks each form has opened.
    counts: Vec<(&'static str, u32)>,
}

impl Reader {
    /// Writing a name again updates that frame, so the latest block keeps the plain id and the
    /// earlier ones are numbered `name~1`, `name~2`.
    fn claim(&mut self, name: &str) {
        let Some(held) = self.doc.position(name) else { return };
        let mut n = 1;
        while self.doc.position(&format!("{name}~{n}")).is_some() {
            n += 1;
        }
        self.doc.forms[held].id = format!("{name}~{n}");
    }

    /// The names `Session` gives unnamed blocks: counted per form, skipping any in use.
    fn default_name(&mut self, form: &'static str) -> String {
        loop {
            let name = self.counted_name(form);
            if self.doc.position(&name).is_none() {
                return name;
            }
        }
    }

    fn counted_name(&mut self, form: &'static str) -> String {
        let base = form.rsplit('.').next().unwrap_or(form);
        let count = match self.counts.iter_mut().find(|(known, _)| *known == form) {
            Some((_, n)) => {
                *n += 1;
                *n
            }
            None => {
                self.counts.push((form, 1));
                1
            }
        };
        if count == 1 {
            base.to_string()
        } else {
            format!("{base}{count}")
        }
    }

    fn bare(&mut self, raw: &str) {
        if let Some(block) = self.open.and_then(|i| self.doc.forms.get_mut(i)).filter(|b| b.bare) {
            block.source.push('\n');
            block.source.push_str(raw);
            return;
        }
        if raw.trim().is_empty() {
            return;
        }
        let wanted = self.named.take().unwrap_or_else(|| {
            let runs = self.doc.forms.iter().filter(|b| b.bare).count();
            if runs == 0 { "board".to_string() } else { format!("board#{}", runs + 1) }
        });
        self.claim(&wanted);
        let id = wanted;
        self.open = Some(self.doc.forms.len());
        self.doc.forms.push(FormBlock { id, form: DEFAULT_FORM.into(), args: String::new(), source: raw.into(), bare: true });
    }

    fn header(&mut self, raw: &str, rest: &str) {
        let rest = rest
            .trim_start()
            .strip_prefix("form")
            .filter(|after| after.starts_with(char::is_whitespace))
            .map_or(rest.trim_start(), str::trim_start);
        let mut parts = rest.splitn(3, char::is_whitespace);
        let id = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        let args = parts.next().unwrap_or("").trim();
        if id.is_empty() || id == "end" {
            self.open = None;
            self.named = name.starts_with("board").then(|| name.to_string());
            return;
        }
        self.open = None;
        let Some(form) = registry().get(id) else {
            // An unknown form's header and lines are drawn on the board.
            return self.bare(raw);
        };
        let form = form.card().id;
        let name = if name.is_empty() { self.default_name(form) } else { name.to_string() };
        self.claim(&name);
        let id = name;
        self.open = Some(self.doc.forms.len());
        self.fresh = true;
        self.doc.forms.push(FormBlock { id, form: form.into(), args: args.into(), source: String::new(), bare: false });
    }

    fn line(&mut self, raw: &str) {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix('@') {
            return self.header(raw, rest);
        }
        let Some(block) = self.open.and_then(|i| self.doc.forms.get_mut(i)).filter(|b| !b.bare) else {
            return self.bare(raw);
        };
        // A board verb the form does not take ends the block, as it does while drawing.
        if matches!(overlay_verb_kind(line), Some(OverlayVerb::Board)) {
            let taken = registry().get(&block.form).is_some_and(|f| form_accepts_line(f, &block.id, &block.args, line));
            if !taken {
                self.open = None;
                return self.bare(raw);
            }
        }
        if !std::mem::take(&mut self.fresh) {
            block.source.push('\n');
        }
        block.source.push_str(raw);
    }
}

impl StageDoc {
    pub fn from_source(source: &str) -> Self {
        let mut reader = Reader::default();
        source.lines().for_each(|line| reader.line(line));
        reader.doc
    }

    /// The script that draws these forms. Every block is named, so ids do not move when the
    /// order does.
    pub fn to_source(&self) -> String {
        let mut out = String::new();
        for (i, block) in self.forms.iter().enumerate() {
            let name = block.id.split('~').next().unwrap_or(&block.id);
            if !block.bare {
                out.push_str(&format!("@{} {name}", block.form));
                if !block.args.is_empty() {
                    out.push(' ');
                    out.push_str(&block.args);
                }
                out.push('\n');
            } else if i > 0 || name != "board" {
                out.push_str(&format!("@end {name}\n"));
            }
            if !block.source.is_empty() {
                out.push_str(&block.source);
                out.push('\n');
            }
        }
        out
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.forms.iter().position(|b| b.id == id)
    }

    pub fn get(&self, id: &str) -> Option<&FormBlock> {
        self.forms.iter().find(|b| b.id == id)
    }
}
