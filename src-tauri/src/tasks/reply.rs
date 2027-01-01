//! Reads what the model proposes out of its reply: words for the person, then `<file>`,
//! `<page>` and `<move>` blocks. A tag counts only at the start of a line, so a file about such
//! tags is still a file.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proposed {
    File { path: String, text: String },
    Page { path: String, kind: Option<String>, body: String },
    Move { from: String, to: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub words: String,
    pub changes: Vec<Proposed>,
    /// A file the reply ended in the middle of.
    pub cut_off: Option<String>,
}

/// The value of `name` in a tag such as `<move from="a" to="b"/>`.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag.match_indices(name).map(|(i, _)| i).find(|i| tag[..*i].ends_with(char::is_whitespace))?;
    let rest = tag[at + name.len()..].trim_start().strip_prefix('=')?.trim_start();
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let value = rest[1..].split(quote).next()?;
    let plain = value
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    Some(plain.trim().to_string())
}

/// The body without a code fence put around all of it, which is no part of the file.
fn unfenced(lines: &[&str]) -> String {
    // The fence the first line opens is closed by the last one, not by one before it.
    let mut depth = 0_usize;
    let closed_at = lines.iter().position(|line| {
        if line.trim_end() == "```" && depth > 0 {
            depth -= 1;
        } else if line.starts_with("```") {
            depth += 1;
        }
        depth == 0
    });
    let fenced = lines.len() >= 2 && closed_at == Some(lines.len() - 1);
    let lines = if fenced { &lines[1..lines.len() - 1] } else { lines };
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    text
}

pub fn parse(reply: &str) -> Reply {
    let mut out = Reply::default();
    let mut words = Vec::new();
    let mut lines = reply.lines();
    while let Some(line) = lines.next() {
        let tag = line.trim();
        if tag.starts_with("<move ") {
            if let (Some(from), Some(to)) = (attribute(tag, "from"), attribute(tag, "to")) {
                out.changes.push(Proposed::Move { from, to });
            }
            continue;
        }
        let close = match tag {
            t if t.starts_with("<file ") => "</file>",
            t if t.starts_with("<page ") => "</page>",
            "</move>" => continue,
            _ => {
                words.push(line);
                continue;
            }
        };
        let Some(path) = attribute(tag, "path") else { continue };
        let mut body = Vec::new();
        let mut closed = false;
        for line in lines.by_ref() {
            if line.trim_end() == close {
                closed = true;
                break;
            }
            body.push(line);
        }
        if !closed {
            out.cut_off = Some(path);
        } else if close == "</page>" {
            out.changes.push(Proposed::Page { path, kind: attribute(tag, "kind"), body: unfenced(&body) });
        } else {
            out.changes.push(Proposed::File { path, text: unfenced(&body) });
        }
    }
    out.words = words.join("\n").trim().to_string();
    out
}

/// The words of a reply that is still being written, without a tag that has only begun.
pub fn words_so_far(reply: &str) -> String {
    let settled = match reply.rsplit_once('\n') {
        Some((before, last)) if last.trim_start().starts_with('<') => before,
        None if reply.trim_start().starts_with('<') => "",
        _ => reply,
    };
    parse(settled).words
}

/// The file being written at the end of a reply that is still coming.
pub fn being_written(reply: &str) -> Option<String> {
    parse(reply).cut_off
}

/// The paths of `<read path="..."/>` lines.
pub fn wanted(reply: &str) -> Vec<String> {
    reply.lines().map(str::trim).filter(|l| l.starts_with("<read ")).filter_map(|l| attribute(l, "path")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_files_pages_and_moves_come_apart() {
        let reply = "Two things.\n\n<file path=\"notes/Q&amp;A.md\">\n# Q\n\n```rust\nlet s = \"</file> inline\";\n```\n</file>\n\
<move from='a b.pdf' to=\"Bills/a b.pdf\"/>\n<page kind=\"stage\" path=\"Map.html\">\nscene \"Map\"\n</page>\nDone.";
        let parsed = parse(reply);
        assert_eq!(parsed.words, "Two things.\n\nDone.");
        assert_eq!(
            parsed.changes,
            [
                Proposed::File {
                    path: "notes/Q&A.md".into(),
                    text: "# Q\n\n```rust\nlet s = \"</file> inline\";\n```\n".into()
                },
                Proposed::Move { from: "a b.pdf".into(), to: "Bills/a b.pdf".into() },
                Proposed::Page { path: "Map.html".into(), kind: Some("stage".into()), body: "scene \"Map\"\n".into() },
            ]
        );
        assert_eq!(parsed.cut_off, None);
    }

    #[test]
    fn a_file_the_reply_stopped_in_is_never_proposed() {
        let parsed = parse("Here.\n<file path=\"long.md\">\n# Half a");
        assert_eq!((parsed.changes.len(), parsed.cut_off.as_deref()), (0, Some("long.md")));
        assert_eq!(words_so_far("Here.\n<fi"), "Here.");
        assert_eq!(being_written("Here.\n<file path=\"long.md\">\n# Half a").as_deref(), Some("long.md"));
    }

    #[test]
    fn a_fence_around_the_whole_file_is_not_part_of_it() {
        let text = |reply: &str| match &parse(reply).changes[0] {
            Proposed::File { text, .. } => text.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(text("<file path=\"a.py\">\n```python\nx = 1\n```\n</file>"), "x = 1\n");
        let two = "```a\n1\n```\nand\n```b\n2\n```\n";
        assert_eq!(text(&format!("<file path=\"a.md\">\n{two}</file>")), two);
    }
}
