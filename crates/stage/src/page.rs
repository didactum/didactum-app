//! The saved artifact: one `index.html`, the file the viewer, the version stepper and the
//! standalone export already read. Also the single home of the shell and escaping helpers.
use crate::ir::Op;
use crate::session::{Session, StageDelta};

pub fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// JSON or script body that cannot end the `<script>` it sits in while remaining valid JSON.
pub fn escape_script(raw: &str) -> String {
    raw.replace("</", "\\u003c/").replace("<!--", "\\u003c!--")
}

/// Extracts the embedded Stage source script from a saved `stage_html` page so `<stage edit:ID>`
/// can patch an existing lesson instead of wiping it.
pub fn extract_stage_source(html: &str) -> Option<String> {
    const OPEN: &str = "<script type=\"text/x-didactum-stage\">";
    const CLOSE: &str = "</script>";
    let start = html.find(OPEN)? + OPEN.len();
    let rest = &html[start..];
    let end = rest.find(CLOSE)?;
    let body = rest[..end].strip_prefix('\n').unwrap_or(&rest[..end]);
    // Current pages store the source as a JSON-encoded string (lossless round-trip for literal
    // `</`, `<!--`, `\u003c/`, etc. without blind string replacement).
    if body.trim_start().starts_with('"') {
        if let Ok(decoded) = serde_json::from_str::<String>(body.trim()) {
            return (!decoded.trim().is_empty()).then_some(decoded);
        }
    }
    let unescaped = body
        .replace("\\u003c/", "</")
        .replace("\\u003c!--", "<!--")
        .replace("<\\/", "</")
        .replace("<\\!--", "<!--");
    (!unescaped.trim().is_empty()).then_some(unescaped)
}

pub struct Shell<'a> {
    pub title: &'a str,
    pub lang: &'a str,
    pub dir: &'a str,
    pub css: &'a str,
    pub body: &'a str,
}

pub fn shell(page: &Shell<'_>) -> String {
    format!(
        "<!doctype html>\n<html lang=\"{}\" dir=\"{}\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"color-scheme\" content=\"dark light\">\n<title>{}</title>\n<style>{}</style>\n</head>\n<body>\n{}\n</body>\n</html>\n",
        page.lang,
        page.dir,
        escape_html(page.title),
        page.css,
        page.body
    )
}

/// What the learner reads when nothing can run, and what full-text search indexes.
/// Hidden misconception-hunt `Mark { why, hidden: true }` ops are skipped so nothing leaks.
pub fn transcript(scene: &[(String, Op)]) -> String {
    let mut out = String::new();
    for (_, op) in scene {
        let line = match op {
            Op::Scene { title } => format!("<h1>{}</h1>", escape_html(title)),
            Op::Put { label, .. } if !label.is_empty() => format!("<li>{}</li>", escape_html(label)),
            Op::Link { label, .. } if !label.is_empty() => {
                format!("<li>{}</li>", escape_html(label))
            }
            Op::Text { text, .. } => format!("<p>{}</p>", escape_html(text)),
            Op::Svg { label, .. } if !label.is_empty() => format!("<li>{}</li>", escape_html(label)),
            Op::Say { text, .. } => format!("<p>{}</p>", escape_html(text)),
            Op::Handle { label, .. } if !label.is_empty() => {
                format!("<li>{}</li>", escape_html(label))
            }
            _ => continue,
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// The delta log a saved page replays: what went over the wire, so the saved page and the live
/// page run one player. A form that streamed in sent its embed again with every line; only the one
/// that was kept is saved, since a 3D scene is large and the player would throw the others away.
pub fn saved_log(session: &Session) -> Vec<StageDelta> {
    let mut log = session.log().to_vec();
    let mut replaced: Vec<String> = Vec::new();
    for delta in log.iter_mut().rev() {
        let mut kept: Vec<Op> = Vec::with_capacity(delta.ops.len());
        for op in std::mem::take(&mut delta.ops).into_iter().rev() {
            if matches!(op, Op::Embed { .. }) && replaced.contains(&delta.frame) {
                continue;
            }
            if op == Op::Clear {
                replaced.push(delta.frame.clone());
            }
            kept.push(op);
        }
        kept.reverse();
        delta.ops = kept;
    }
    log
}

/// The whole stage as one page: the script (so it can be read back and edited), the
/// [`saved_log`], and a transcript.
pub fn stage_html(session: &Session, title: &str, lang: &str, dir: &str) -> String {
    let ops = serde_json::to_string(&saved_log(session)).unwrap_or_else(|_| "[]".into());
    let src_json = serde_json::to_string(session.source()).unwrap_or_else(|_| "\"\"".into());
    let body = format!(
        "<didactum-stage data-ir=\"{}\">\n<script type=\"text/x-didactum-stage\">{}</script>\n<script type=\"application/json\">{}</script>\n<noscript>\n{}</noscript>\n</didactum-stage>",
        crate::ir::IR_VERSION,
        escape_script(&src_json),
        escape_script(&ops),
        transcript(session.scene()),
    );
    shell(&Shell { title, lang, dir, css: "html,body{height:100%;margin:0}", body: &body })
}
