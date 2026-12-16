//! Keeps the wrong beliefs Teacher Sight sees: each is recorded against the lesson named after its
//! topic. A topic with no lesson gets one, holding what to check.

use db::{CreateExplainerInput, DbError, Misconception};
use protocol::validation::slugify;
use protocol::{Difficulty, ExplainerKind};

use crate::cast_sight::MisconceptionNote;
use crate::state::{AppEvent, AppState};

/// Tag of lessons this module wrote; only those are rewritten as new beliefs arrive.
const CAST_LESSON_TAG: &str = "cast-notes";

pub fn save_misconception(state: &AppState, note: &MisconceptionNote) -> Result<(), String> {
    let db = state.db();
    let err = |e: DbError| e.to_string();
    let slug = slugify(&note.topic);
    let existing = db.get_explainer(&slug).ok();

    let (id, ours) = match existing {
        Some(found) => {
            let ours = found.summary.tags.iter().any(|t| t == CAST_LESSON_TAG);
            (found.summary.id, ours)
        }
        None => {
            let html = lesson_html(&note.topic, &[(&note.concept, &note.wrong_belief, &note.correction)]);
            let made = db
                .create_explainer(CreateExplainerInput {
                    title: note.topic.clone(),
                    slug: Some(slug),
                    kind: ExplainerKind::Lesson,
                    difficulty: Difficulty::Intermediate,
                    summary: note.correction.clone(),
                    subject: None,
                    topic: None,
                    tags: vec![CAST_LESSON_TAG.to_string()],
                    pinned: false,
                    html_body: html.clone(),
                    version_note: None,
                    state: None,
                    store: None,
                })
                .map_err(err)?;
            let id = made.summary.id;
            if let Err(e) = write_page(state, &id, made.summary.current_version, html) {
                let _ = db.delete_explainer(&id);
                return Err(e);
            }
            (id, true)
        }
    };

    let saved = db
        .record_misconception(&id, &note.concept, &note.wrong_belief, &note.correction)
        .map_err(err)?;

    let detail = db.get_explainer(&id).map_err(err)?;
    let mut version = detail.summary.current_version;
    if ours && saved.hits == 1 {
        let open: Vec<Misconception> = db.list_open_misconceptions(Some(&id)).map_err(err)?;
        // A lesson created just now already shows its only belief.
        if open.len() > 1 {
            let rows: Vec<(&str, &str, &str)> = open
                .iter()
                .map(|m| (m.concept.as_str(), m.wrong_belief.as_str(), m.correction.as_str()))
                .collect();
            let html = lesson_html(&detail.summary.title, &rows);
            version += 1;
            write_page(state, &id, version, html.clone())?;
            db.record_explainer_version(&id, &html, "Cast notes", None, None)
                .map_err(err)?;
        }
    }

    state.emit(AppEvent::library_changed(
        Some(id),
        Some(detail.summary.slug),
        Some(version),
    ));
    Ok(())
}

fn write_page(state: &AppState, id: &str, version: i64, html: String) -> Result<(), String> {
    state
        .blobs()
        .write_explainer_files(id, version, &[("index.html".to_string(), html.into_bytes())])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `rows` are `(concept, wrong belief, correction)`, all model text, so everything is escaped.
fn lesson_html(title: &str, rows: &[(&str, &str, &str)]) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let title = esc(title);
    let mut body = String::new();
    for (concept, wrong, right) in rows {
        body.push_str(&format!(
            "<section><h2>{}</h2><p><s>{}</s></p><p><strong>{}</strong></p></section>\n",
            esc(concept),
            esc(wrong),
            esc(right)
        ));
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\"><title>{title}</title><style>body{{max-width:40rem;margin:0 auto;padding:2rem 1.25rem;font:1rem/1.6 system-ui,sans-serif}}section{{margin-top:2rem}}s{{opacity:.65}}</style></head><body>\n<h1 dir=\"auto\">{title}</h1>\n{body}</body></html>"
    )
}
