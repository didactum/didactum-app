//! The saved artifact: one `index.html`, the file the viewer, the version stepper and the
//! standalone export already read. Also the single home of the shell and escaping helpers.
use crate::ir::Op;
use crate::session::Session;

pub fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// JSON or script body that cannot end the `<script>` it sits in.
pub fn escape_script(raw: &str) -> String {
    raw.replace("</", "<\\/").replace("<!--", "<\\!--")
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

/// The whole stage as one page: the script (so it can be read back and edited), the delta log
/// exactly as it went over the wire (so the saved page and the live page run one player), and a
/// transcript.
pub fn stage_html(session: &Session, title: &str, lang: &str, dir: &str) -> String {
    let ops = serde_json::to_string(&session.log()).unwrap_or_else(|_| "[]".into());
    let body = format!(
        "<didactum-stage data-ir=\"{}\">\n<script type=\"text/x-didactum-stage\">\n{}</script>\n<script type=\"application/json\">{}</script>\n<noscript>\n{}</noscript>\n</didactum-stage>",
        crate::ir::IR_VERSION,
        escape_script(session.source()),
        escape_script(&ops),
        transcript(session.scene()),
    );
    shell(&Shell { title, lang, dir, css: "html,body{height:100%;margin:0}", body: &body })
}
