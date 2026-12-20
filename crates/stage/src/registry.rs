//! Every form, discovered at build time. Help text is a funnel, so what the agent reads stays
//! small however many forms exist.
use crate::form::{ExpressionForm, FormCard, Senses};

mod generated {
    include!(concat!(env!("OUT_DIR"), "/forms.rs"));
}

/// The form bare lines belong to.
pub const DEFAULT_FORM: &str = "board";
/// The family index is the only registry text that is always in context.
pub const INDEX_BUDGET_CHARS: usize = 900;
const FAMILY_LINES: usize = 30;

pub struct Registry {
    forms: &'static [(&'static str, &'static dyn ExpressionForm)],
}

pub fn registry() -> &'static Registry {
    static REGISTRY: Registry = Registry { forms: generated::FORMS };
    &REGISTRY
}

impl Registry {
    /// `(id from the file path, form)`, in path order.
    pub fn entries(&self) -> &'static [(&'static str, &'static dyn ExpressionForm)] {
        self.forms
    }

    pub fn cards(&self, caps: Senses) -> impl Iterator<Item = &'static FormCard> + '_ {
        self.forms.iter().map(|(_, f)| f.card()).filter(move |c| c.senses.within(caps))
    }

    /// Exact id, else the one form whose name (after the family) matches: `k8s` finds `arch.k8s`.
    pub fn get(&self, id: &str) -> Option<&'static dyn ExpressionForm> {
        let wanted = id.trim().to_ascii_lowercase();
        if let Some((_, form)) = self.forms.iter().find(|(known, _)| *known == wanted) {
            return Some(*form);
        }
        let mut by_name = self
            .forms
            .iter()
            .filter(|(known, _)| known.rsplit('.').next() == Some(wanted.as_str()));
        match (by_name.next(), by_name.next()) {
            (Some((_, form)), None) => Some(*form),
            _ => None,
        }
    }

    /// Ids worth offering for a name that matched nothing.
    pub fn nearest(&self, id: &str) -> Vec<&'static str> {
        let wanted = id.trim().to_ascii_lowercase();
        let family = wanted.split('.').next().unwrap_or("");
        let name = wanted.rsplit('.').next().unwrap_or("");
        self.forms
            .iter()
            .map(|(known, _)| *known)
            .filter(|known| known.starts_with(family) || (!name.is_empty() && known.contains(name)))
            .take(5)
            .collect()
    }

    /// Suggests a richer non-board form when `aim` strongly names one of its keywords.
    pub fn suggest_better_form(&self, aim: &str, caps: Senses) -> Option<&'static str> {
        let split = |text: &str| -> Vec<String> {
            text.to_ascii_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() >= 3)
                .map(str::to_string)
                .collect()
        };
        let words = split(aim);
        if words.is_empty() {
            return None;
        }
        let mut best: Option<(usize, &'static str)> = None;
        for card in self.cards(caps) {
            if card.id == DEFAULT_FORM {
                continue;
            }
            let hits = card
                .keywords
                .iter()
                .filter(|kw| {
                    let kw_low = kw.to_ascii_lowercase();
                    !kw_low.contains(' ') && words.contains(&kw_low)
                })
                .count();
            if hits > 0 && best.is_none_or(|(score, _)| hits > score) {
                best = Some((hits, card.id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// Tier 0. One line per family, form names trimmed until the whole index fits the budget.
    pub fn index(&self, caps: Senses) -> String {
        let mut families: Vec<(&str, Vec<&str>)> = Vec::new();
        for card in self.cards(caps) {
            let name = card.id.rsplit('.').next().unwrap_or(card.id);
            match families.iter_mut().find(|(family, _)| *family == card.family()) {
                Some((_, names)) => names.push(name),
                None => families.push((card.family(), vec![name])),
            }
        }
        for shown in (0..=6).rev() {
            let text: String = families
                .iter()
                .map(|(family, names)| match (shown, names.len()) {
                    (0, n) => format!("{family} ({n})\n"),
                    (_, 1) if names[0] == *family => format!("{family}\n"),
                    (_, n) if n <= shown => format!("{family}: {}\n", names.join(", ")),
                    (_, n) => format!("{family}: {} (+{})\n", names[..shown].join(", "), n - shown),
                })
                .collect();
            if text.len() <= INDEX_BUDGET_CHARS || shown == 0 {
                return text;
            }
        }
        unreachable!("the loop returns at shown == 0")
    }

    /// Tier 1. The forms of one family, one line each on when to use it.
    pub fn family(&self, family: &str, caps: Senses) -> Option<String> {
        let cards: Vec<_> = self.cards(caps).filter(|c| c.family() == family).collect();
        if cards.is_empty() {
            return None;
        }
        let mut text: String = cards
            .iter()
            .take(FAMILY_LINES)
            .map(|c| format!("{}: {}\n", c.id, c.when_to_use))
            .collect();
        if cards.len() > FAMILY_LINES {
            text.push_str(&format!(
                "(+{} more: ask with search words)\n",
                cards.len() - FAMILY_LINES
            ));
        }
        Some(text)
    }

    /// Tier 2. Everything needed to write one form.
    pub fn card_text(card: &FormCard) -> String {
        let senses: Vec<_> = card.senses.names().collect();
        format!(
            "@{} ({})\n{}\nSyntax: {}\nExample:\n@{}\n{}\n",
            card.id,
            senses.join(", "),
            card.when_to_use,
            card.syntax_hint,
            card.id,
            card.example
        )
    }

    /// The funnel: nothing lists families, a family lists its forms, an id gives its card, and
    /// anything else is searched over ids, keywords and `when_to_use`.
    pub fn help(&self, topic: Option<&str>, caps: Senses) -> String {
        let topic = topic.map(str::trim).filter(|t| !t.is_empty());
        let Some(topic) = topic else {
            return format!(
                "Families of forms. Ask for a family or a form id.\n{}",
                self.index(caps)
            );
        };
        let lower = topic.to_ascii_lowercase();
        if let Some(form) = self.get(&lower) {
            return Self::card_text(form.card());
        }
        if let Some(listing) = self.family(&lower, caps) {
            return listing;
        }
        // Whole words of three letters or more; a keyword hit outweighs a word in the sentence.
        let split = |text: &str| -> Vec<String> {
            text.split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() >= 3)
                .map(str::to_string)
                .collect()
        };
        let words = split(&lower);
        let mut hits: Vec<(usize, &FormCard)> = self
            .cards(caps)
            .filter_map(|card| {
                let keys = split(&format!("{} {}", card.id, card.keywords.join(" ")));
                let prose = split(&card.when_to_use.to_ascii_lowercase());
                let score: usize = words
                    .iter()
                    .map(|w| 2 * usize::from(keys.contains(w)) + usize::from(prose.contains(w)))
                    .sum();
                (score > 0).then_some((score, card))
            })
            .collect();
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.id.cmp(b.1.id)));
        if hits.is_empty() {
            return format!(
                "Nothing matches \"{topic}\". Families:\n{}",
                self.index(caps)
            );
        }
        hits.iter()
            .take(8)
            .map(|(_, c)| format!("{}: {}\n", c.id, c.when_to_use))
            .collect()
    }
}
