//! Keeps what a Cast session teaches. Each wrong belief Teacher Sight sees is recorded against the
//! lesson named after its topic (a topic with no lesson gets one), and a finished session is kept
//! as a recap lesson with its key screens and starter flashcards.

use std::sync::Arc;

use content::BlobStore;
use db::{CreateExplainerInput, DbError, DidactumDb, Misconception, NewFlashcard};
use protocol::escape::escape_html as esc;
use protocol::validation::slugify;
use protocol::{Difficulty, ExplainerKind};
use serde::Deserialize;
use tutor::{extract_json_object, CancelToken, ChatCompletionMessage, TutorError};

use crate::background::{self, Endpoint, Job, YieldSignal};
use crate::cast_sight::{CastRecap, MisconceptionNote};
use crate::state::{AppEvent, AppState, LessonVersionMeta};

const RECAP_TAG: &str = "cast-recap";
const RECAP_IMAGE_MAX_DIM: u32 = 1024;
const MAX_RECAP_CARDS: usize = 8;
const ENRICH_MAX_TOKENS: u32 = 900;
/// Tries before a recap stays as captured; each tutor turn that interrupts one uses it up.
const ENRICH_ATTEMPTS: u32 = 5;

/// Tag of lessons this module wrote; only those are rewritten as new beliefs arrive.
const CAST_LESSON_TAG: &str = "cast-notes";

pub fn save_misconception(state: &AppState, note: &MisconceptionNote) -> Result<(), String> {
    let db = state.db();
    let blobs = state.blobs();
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
            let made = state.persist_new_lesson(
                &db,
                &blobs,
                CreateExplainerInput {
                    title: note.topic.clone(),
                    slug: Some(slug),
                    kind: ExplainerKind::Lesson,
                    difficulty: Difficulty::Intermediate,
                    summary: note.correction.clone(),
                    subject: None,
                    topic: None,
                    tags: vec![CAST_LESSON_TAG.to_string()],
                    pinned: false,
                    html_body: html,
                    version_note: None,
                    state: None,
                    store: None,
                },
                "lesson page",
            )?;
            (made.summary.id, true)
        }
    };

    let saved = db
        .record_misconception(&id, &note.concept, &note.wrong_belief, &note.correction)
        .map_err(err)?;

    let mut detail = db.get_explainer(&id).map_err(err)?;
    if ours && saved.hits == 1 {
        let open: Vec<Misconception> = db.list_open_misconceptions(Some(&id)).map_err(err)?;
        // A lesson created just now already shows its only belief.
        if open.len() > 1 {
            let rows: Vec<(&str, &str, &str)> = open
                .iter()
                .map(|m| (m.concept.as_str(), m.wrong_belief.as_str(), m.correction.as_str()))
                .collect();
            let html = lesson_html(&detail.summary.title, &rows);
            detail = state.persist_lesson_version(
                &db,
                &blobs,
                &id,
                &html,
                LessonVersionMeta { note: "Cast notes", title: None, summary: None, what: "lesson page" },
            )?;
        }
    }

    state.announce_lesson(&detail);
    Ok(())
}

/// `rows` are `(concept, wrong belief, correction)`, all model text, so everything is escaped.
fn lesson_html(title: &str, rows: &[(&str, &str, &str)]) -> String {
    let mut body = String::new();
    for (concept, wrong, right) in rows {
        body.push_str(&format!(
            "<section><h2>{}</h2><p><s>{}</s></p><p><strong>{}</strong></p></section>\n",
            esc(concept),
            esc(wrong),
            esc(right)
        ));
    }
    page(title, &body)
}

fn page(title: &str, body: &str) -> String {
    let head = concat!(
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n",
        "<meta name=\"color-scheme\" content=\"light dark\">\n",
        "<style>body{max-width:40rem;margin:0 auto;padding:2rem 1.25rem;font:1rem/1.6 system-ui,sans-serif}",
        "section,figure{margin:2rem 0 0}img{max-width:100%;height:auto;border-radius:8px}s{opacity:.65}</style>"
    );
    let full_body = format!("<h1 dir=\"auto\">{}</h1>\n{body}", esc(title));
    protocol::markup::HtmlDocument::compose(title, head, &full_body).into_html()
}

/// Saves a finished session as a recap lesson with starter flashcards, built only from what was
/// captured so it works offline. A warm local model then adds its own summary and cards.
pub fn save_recap(state: &Arc<AppState>, recap: &CastRecap) -> Result<(), String> {
    let db = state.db();
    let blobs = state.blobs();
    save_recap_to_profile(state, &db, &blobs, recap)
}

/// Same as [`save_recap`], targeting a specific learner's `(db, blobs)` captured before a
/// profile switch so background recap persistence never writes into a newly activated learner.
pub fn save_recap_to_profile(
    state: &Arc<AppState>,
    db: &DidactumDb,
    blobs: &Arc<BlobStore>,
    recap: &CastRecap,
) -> Result<(), String> {
    let subject = recap
        .notes
        .iter()
        .rev()
        .find_map(|n| n.topic.clone())
        .or_else(|| Some(recap.device_name.clone()).filter(|d| !d.is_empty()));
    let title = match subject {
        Some(subject) => format!("Cast · {subject}"),
        None => "Cast".to_string(),
    };
    let html = recap_html(&title, recap, None);
    let summary = recap
        .notes
        .last()
        .map(|n| n.observation.clone())
        .unwrap_or_else(|| recap.device_name.clone());
    let made = state.persist_new_lesson(
        db,
        blobs,
        CreateExplainerInput {
            title: title.clone(),
            kind: ExplainerKind::Lesson,
            difficulty: Difficulty::Intermediate,
            summary,
            tags: vec![RECAP_TAG.to_string()],
            html_body: html,
            ..CreateExplainerInput::default()
        },
        "recap page",
    )?;
    let (id, slug) = (made.summary.id, made.summary.slug);
    if let Err(e) = db.add_flashcards(&id, starter_cards(&title, recap)) {
        let _ = db.purge_explainer(&id);
        return Err(e.to_string());
    }
    if let Err(e) = db.record_study_session(db::RecordStudySessionInput {
        kind: protocol::StudySessionKind::CastRecap,
        explainer_id: Some(id.clone()),
        title: Some(title.clone()),
        ..Default::default()
    }) {
        let _ = db.delete_explainer(&id);
        return Err(e.to_string());
    }
    state.emit(AppEvent::cast_recap(id.clone(), slug));
    spawn_enrichment(state, db.clone(), Arc::clone(blobs), id, title, recap.clone());
    Ok(())
}

fn recap_html(title: &str, recap: &CastRecap, summary: Option<&str>) -> String {
    let mut body = String::new();
    let mut paragraph = |tag: &str, text: &str| {
        body.push_str(&format!("<{tag} dir=\"auto\">{}</{tag}>\n", esc(text)));
    };
    if let Some(summary) = summary {
        paragraph("p", summary);
    }
    for (snap, bytes) in &recap.snapshots {
        let (mime, bytes) = match tutor::normalize_image_to_jpeg(bytes, RECAP_IMAGE_MAX_DIM) {
            Ok(jpeg) => ("image/jpeg", jpeg),
            Err(_) => (snap.mime_type.as_str(), bytes.clone()),
        };
        let caption = recap
            .notes
            .iter()
            .rev()
            .find(|n| n.snapshot_id == snap.id)
            .map(|n| n.observation.as_str())
            .or(snap.ocr_text.as_deref())
            .unwrap_or_default();
        body.push_str(&format!(
            "<figure><img src=\"{}\" alt=\"{}\"><figcaption dir=\"auto\">{}</figcaption></figure>\n",
            esc(&tutor::data_uri(mime, &bytes)),
            esc(caption),
            esc(caption)
        ));
    }
    for note in &recap.notes {
        body.push_str(&format!(
            "<section><h2 dir=\"auto\">{}</h2><p dir=\"auto\">{}</p></section>\n",
            esc(&note.headline),
            esc(&note.feedback)
        ));
    }
    for (_, m) in &recap.misconceptions {
        body.push_str(&format!(
            "<section><h2 dir=\"auto\">{}</h2><p><s>{}</s></p><p><strong>{}</strong></p></section>\n",
            esc(&m.concept),
            esc(&m.wrong_belief),
            esc(&m.correction)
        ));
    }
    for utt in &recap.utterances {
        body.push_str(&format!("<blockquote dir=\"auto\">{}</blockquote>\n", esc(&utt.text)));
    }
    page(title, &body)
}

/// Cards from, in order: wrong beliefs, the coach's follow-up questions, and `term: meaning` or
/// `left = right` lines read on screen. A session with none of those still gets one.
fn starter_cards(title: &str, recap: &CastRecap) -> Vec<NewFlashcard> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (_, m) in &recap.misconceptions {
        pairs.push((format!("{}: “{}” ✗ → ?", m.concept, m.wrong_belief), m.correction.clone()));
    }
    for note in &recap.notes {
        if let Some(question) = &note.suggested_prompt {
            pairs.push((question.clone(), note.feedback.clone()));
        }
    }
    for line in recap
        .snapshots
        .iter()
        .filter_map(|(s, _)| s.ocr_text.as_deref())
        .flat_map(str::lines)
    {
        if let Some((left, right)) = line.split_once(" = ").or_else(|| line.split_once(": ")) {
            pairs.push((format!("{} → ?", left.trim()), right.trim().to_string()));
        }
    }
    let mut cards = fresh_cards(pairs, &mut Vec::new(), MAX_RECAP_CARDS);
    if cards.is_empty() {
        let back = recap
            .notes
            .first()
            .map(|n| n.observation.clone())
            .or_else(|| recap.snapshots.iter().find_map(|(s, _)| s.ocr_text.clone()))
            .or_else(|| recap.utterances.first().map(|u| u.text.clone()))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| title.to_string());
        cards.push(NewFlashcard {
            front: format!("What was on screen? {title}"),
            back,
            hint: None,
        });
    }
    cards
}

/// Non-blank pairs whose front is not in `taken` yet.
fn fresh_cards(pairs: Vec<(String, String)>, taken: &mut Vec<String>, max: usize) -> Vec<NewFlashcard> {
    let mut cards = Vec::new();
    for (front, back) in pairs {
        let (front, back) = (front.trim().to_string(), back.trim().to_string());
        if front.is_empty() || back.is_empty() || taken.contains(&front) || cards.len() >= max {
            continue;
        }
        taken.push(front.clone());
        cards.push(NewFlashcard { front, back, hint: None });
    }
    cards
}

#[derive(Deserialize)]
struct Enrichment {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    cards: Vec<EnrichedCard>,
}

#[derive(Deserialize)]
struct EnrichedCard {
    front: String,
    back: String,
}

/// Only the local engine is asked, so this is safe in Strict Offline Mode. It waits for the tutor to be
/// idle and starts over after yielding to a turn.
fn spawn_enrichment(
    state: &Arc<AppState>,
    db: DidactumDb,
    blobs: Arc<BlobStore>,
    id: String,
    title: String,
    recap: CastRecap,
) {
    let Some(endpoint) = Endpoint::local(state) else {
        return;
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let language = crate::tutor_host::load_learner_profile(&db).language;
    let state = Arc::clone(state);
    runtime.spawn(async move {
        let mut seen = String::new();
        for note in &recap.notes {
            seen.push_str(&format!("Screen: {} {}\n", note.observation, note.feedback));
        }
        for text in recap.snapshots.iter().filter_map(|(s, _)| s.ocr_text.as_deref()) {
            seen.push_str(&format!("Text on screen: {text}\n"));
        }
        for utt in &recap.utterances {
            seen.push_str(&format!("Learner said: {}\n", utt.text));
        }
        if seen.is_empty() {
            return;
        }
        let messages = [
            ChatCompletionMessage::system(format!(
                "Recap a study session for the learner. Reply with one JSON object only: \
                 {{\"summary\":\"2-3 sentences\",\"cards\":[{{\"front\":\"question\",\"back\":\"answer\"}}]}} \
                 with 3 to 6 cards drawn only from the notes. Write in {language}."
            )),
            ChatCompletionMessage::user_text(seen),
        ];
        let job = Job {
            affinity_key: "didactum-cast-recap",
            max_tokens: ENRICH_MAX_TOKENS,
            temperature: 0.2,
        };
        let mut reply = Err(TutorError::Cancelled);
        for _ in 0..ENRICH_ATTEMPTS {
            YieldSignal::tutor_turns(&state).idle().await;
            let mut signal = YieldSignal::tutor_turns(&state);
            reply = background::complete(&endpoint, job, &messages, &mut signal, &CancelToken::new()).await;
            if !matches!(reply, Err(TutorError::Cancelled)) {
                break;
            }
        }
        let applied = reply
            .map_err(|e| e.to_string())
            .and_then(|r| apply_enrichment(&state, &db, &blobs, &id, &title, &recap, &r));
        if let Err(error) = applied {
            tracing::debug!(%error, "cast recap kept without local model enrichment");
        }
    });
}

fn apply_enrichment(
    state: &AppState,
    db: &DidactumDb,
    blobs: &BlobStore,
    id: &str,
    title: &str,
    recap: &CastRecap,
    reply: &str,
) -> Result<(), String> {
    let err = |e: DbError| e.to_string();
    let json = extract_json_object(reply).ok_or("no JSON object in the reply")?;
    let found: Enrichment = serde_json::from_value(json).map_err(|e| e.to_string())?;
    let mut detail = db.get_explainer(id).map_err(err)?;
    let mut taken: Vec<String> = starter_cards(title, recap).into_iter().map(|c| c.front).collect();
    let pairs = found.cards.into_iter().map(|c| (c.front, c.back)).collect();
    db.add_flashcards(id, fresh_cards(pairs, &mut taken, MAX_RECAP_CARDS))
        .map_err(err)?;
    let summary = found.summary.trim();
    // Never write over a page that changed since the recap was saved.
    if !summary.is_empty() && detail.summary.current_version == 1 {
        let html = recap_html(title, recap, Some(summary));
        detail = state.persist_lesson_version(
            db,
            blobs,
            id,
            &html,
            LessonVersionMeta { note: "Cast recap", title: None, summary: Some(summary), what: "recap page" },
        )?;
    }
    state.announce_lesson(&detail);
    Ok(())
}
