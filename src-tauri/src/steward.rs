//! Studio Steward: a single-flight idle worker that tidies the library after a learner finishes a
//! quiz or keeps missing a card. Everything lands silently in SQLite (cards, links, a warm hint
//! on the explainer); nothing is announced. A model is used only when the machine has room for it,
//! otherwise full-text templates write the same result.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use db::{DidactumDb, NewFlashcard};
use protocol::{LinkRelation, SearchQuery};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tutor::steward::{
    self, Calibration, CardDraft, Gates, QuizOutcome, Resources, Tier, EXPLAINER_COOLDOWN_SECS,
    HINT_KEY, LAPSE_AT, MAX_TOKENS,
};
use tutor::{CancelToken, ChatCompletionMessage, InklingClient, InklingClientConfig};

use crate::cast_sight::SightStatus;
use crate::state::{AppEvent, AppState};

/// SQLite `settings` key (per learner) holding [`Calibration`].
pub const SETTING_CALIBRATION: &str = "implicit_calibration";

const QUEUE_DEPTH: usize = 8;
const SWEEP_DELAY: Duration = Duration::from_secs(20);
const YIELD_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub enum Job {
    /// A finished quiz: always feeds calibration; rescues or points ahead by score.
    Quiz { explainer_id: String, score: f64, missed: Vec<String> },
    /// A card that lapsed `LAPSE_AT` times or more.
    Lapse { explainer_id: String, front: String, back: String },
    /// Library-wide deterministic pass.
    Sweep,
}

#[derive(Debug)]
struct Envelope {
    profile_id: String,
    job: Job,
}

struct Worker {
    tx: mpsc::Sender<Envelope>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct Ledger {
    last_turn_end: Option<i64>,
    last_pass: HashMap<String, i64>,
    day: i64,
    llm_calls: u32,
}

#[derive(Default)]
pub struct StewardEngine {
    worker: Mutex<Option<Worker>>,
    ledger: Mutex<Ledger>,
    inflight: Mutex<Option<CancelToken>>,
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl StewardEngine {
    pub fn new() -> Self {
        Self::default()
    }

    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A tutor turn started: a model call in flight yields at once.
    pub fn note_turn_started(&self) {
        if let Some(token) = self.inflight.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            token.cancel();
        }
    }

    /// A tutor turn ended: the post-turn cooldown starts.
    pub fn note_turn_finished(&self) {
        self.ledger().last_turn_end = Some(now_secs());
    }

    /// Queues a job for the active learner. Drops it when the queue is full, the runtime is gone,
    /// or the explainer was handled within its cooldown.
    pub fn submit(&self, state: &Arc<AppState>, job: Job) {
        let now = now_secs();
        let key = match &job {
            Job::Quiz { explainer_id, score, missed } if steward::quiz_outcome(*score, missed).is_none() => {
                // Calibration only: no cooldown, and it never reaches the library.
                let _ = explainer_id;
                None
            }
            Job::Quiz { explainer_id, .. } | Job::Lapse { explainer_id, .. } => Some(explainer_id.clone()),
            Job::Sweep => None,
        };
        if let Some(key) = &key {
            let mut ledger = self.ledger();
            if ledger.last_pass.get(key).is_some_and(|t| now - t < EXPLAINER_COOLDOWN_SECS) {
                if let Job::Quiz { explainer_id, score, .. } = &job {
                    drop(ledger);
                    self.send(state, Job::Quiz { explainer_id: explainer_id.clone(), score: *score, missed: Vec::new() });
                }
                return;
            }
            ledger.last_pass.insert(key.clone(), now);
        }
        self.send(state, job);
    }

    fn send(&self, state: &Arc<AppState>, job: Job) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut guard = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        let worker = guard.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel(QUEUE_DEPTH);
            let task = handle.spawn(run_worker(Arc::downgrade(state), rx));
            Worker { tx, task }
        });
        let _ = worker.tx.try_send(Envelope { profile_id: state.active_profile_id(), job });
    }

    /// Queues the first library sweep once the app has settled.
    pub fn schedule_sweep(&self, state: &Arc<AppState>) {
        self.send(state, Job::Sweep);
    }

    /// Cancels a model call in flight and ends the worker.
    pub async fn stop(&self) {
        self.note_turn_started();
        let worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(worker) = worker {
            drop(worker.tx);
            worker.task.abort();
            let _ = worker.task.await;
        }
    }
}

async fn run_worker(state: Weak<AppState>, mut rx: mpsc::Receiver<Envelope>) {
    while let Some(env) = rx.recv().await {
        let Some(state) = state.upgrade() else {
            return;
        };
        if matches!(env.job, Job::Sweep) {
            tokio::time::sleep(SWEEP_DELAY).await;
        }
        if state.active_profile_id() != env.profile_id {
            continue;
        }
        process(&state, env.job).await;
    }
}

fn sample_gates(state: &AppState) -> Gates {
    let status = state.omlx.status();
    let ledger = state.steward.ledger();
    let today = now_secs() / 86_400;
    Gates {
        model_ready: status.running && !status.loading && status.active_model.is_some() && state.omlx.base_url().is_some(),
        generating: state.is_generating(),
        sight_analyzing: state.cast_sight.status().status == SightStatus::Analyzing,
        now_secs: now_secs(),
        last_turn_end_secs: ledger.last_turn_end,
        llm_calls_today: if ledger.day == today { ledger.llm_calls } else { 0 },
        resources: Resources {
            memory_pressure: omlx::memory_pressure().map(str::to_string),
            swap_used_mb: omlx::swap_used_mb(),
            thermal: omlx::hardware::thermal_state().map(str::to_string),
            low_power: omlx::hardware::low_power_mode(),
            total_ram_gb: status.hardware.total_ram_gb,
        },
    }
}

async fn process(state: &Arc<AppState>, job: Job) {
    let profile = state.profiles.active();
    let db = profile.db.clone();
    match job {
        Job::Sweep => {
            sweep(&db);
        }
        Job::Quiz { explainer_id, score, missed } => {
            calibrate(&db, score);
            match steward::quiz_outcome(score, &missed) {
                Some(QuizOutcome::Rescue) => rescue(state, &db, &explainer_id, &missed).await,
                Some(QuizOutcome::Frontier) => frontier(&db, &explainer_id),
                None => {}
            }
            weave_related(&db, &explainer_id);
            repair_lab(&db, &explainer_id);
            sweep(&db);
        }
        Job::Lapse { explainer_id, front, back } => {
            if let Some(card) = steward::template_lapse_card(&front, &back) {
                add_cards(&db, &explainer_id, vec![card]);
            }
            weave_related(&db, &explainer_id);
        }
    }
    state.emit(AppEvent::library_changed(None, None, None));
}

/// Zero-model tier: files unfiled lessons under the active syllabus. No syllabus, no work.
fn sweep(db: &DidactumDb) {
    let _ = db.reclassify_uncategorized_explainers();
}

/// Links an explainer to the lessons that share the most title and tag words with it.
fn weave_related(db: &DidactumDb, explainer_id: &str) {
    let Ok(detail) = db.get_explainer(explainer_id) else {
        return;
    };
    let terms: Vec<String> = steward::overlap_query(&detail.summary.title, &detail.summary.tags)
        .split_whitespace()
        .take(4)
        .map(str::to_string)
        .collect();
    let mut hits: Vec<(String, usize)> = Vec::new();
    for term in &terms {
        let query = SearchQuery { q: term.clone(), limit: Some(8), ..Default::default() };
        for found in db.list_explainers(&query).unwrap_or_default() {
            if found.id == detail.summary.id {
                continue;
            }
            match hits.iter_mut().find(|(id, _)| *id == found.id) {
                Some((_, n)) => *n += 1,
                None => hits.push((found.id, 1)),
            }
        }
    }
    hits.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (id, n) in hits.into_iter().filter(|(_, n)| *n >= 2).take(2) {
        let _ = n;
        if detail.links.iter().any(|l| l.target_id == id) {
            continue;
        }
        let _ = db.link_explainers(&detail.summary.id, &id, LinkRelation::Related);
    }
}

fn add_cards(db: &DidactumDb, explainer_id: &str, cards: Vec<CardDraft>) -> bool {
    if cards.is_empty() {
        return false;
    }
    let cards = cards.into_iter().map(|c| NewFlashcard { front: c.front, back: c.back, hint: c.hint }).collect();
    db.add_flashcards(explainer_id, cards).is_ok()
}

fn store_hint(db: &DidactumDb, explainer_id: &str, kind: &str, prompt: &str) {
    let value = steward::hint_json(kind, prompt, now_secs());
    let _ = db.patch_explainer_store(explainer_id, &[(HINT_KEY.to_string(), Some(value))]);
}

fn lesson_text(state: &AppState, explainer_id: &str, version: i64) -> String {
    state
        .profiles
        .active()
        .blobs
        .read_explainer_file(explainer_id, version, "index.html")
        .map(|blob| db::extract_plain_text(&String::from_utf8_lossy(&blob.bytes)))
        .unwrap_or_default()
}

async fn rescue(state: &Arc<AppState>, db: &DidactumDb, explainer_id: &str, missed: &[String]) {
    let Ok(detail) = db.get_explainer(explainer_id) else {
        return;
    };
    let text = lesson_text(state, &detail.summary.id, detail.summary.current_version);
    let mut cards = Vec::new();
    if steward::choose_tier(&sample_gates(state)) == Tier::Model {
        cards = model_cards(state, &detail.summary.title, missed, &text).await;
    }
    if cards.is_empty() {
        cards = steward::template_rescue_cards(missed, &text);
    }
    add_cards(db, &detail.summary.id, cards);
    store_hint(db, &detail.summary.id, "rescue", &steward::rescue_starter(missed));
}

/// One local-model call, cancelled the moment a turn starts or Teacher Sight begins analysing.
async fn model_cards(state: &Arc<AppState>, title: &str, missed: &[String], text: &str) -> Vec<CardDraft> {
    let (Some(base_url), Some(model)) = (state.omlx.base_url(), state.resolve_active_model()) else {
        return Vec::new();
    };
    let language = crate::tutor_host::load_learner_profile(&state.db()).language;
    let mut cfg = InklingClientConfig::new(base_url, state.omlx.api_key().unwrap_or_default(), model)
        .with_thinking(false)
        .with_priority("background")
        .with_affinity_key("didactum-steward");
    cfg.max_tokens = MAX_TOKENS;
    cfg.temperature = 0.2;
    let client = InklingClient::new(cfg);
    let messages = vec![
        ChatCompletionMessage::system(steward::rescue_system_prompt(&language)),
        ChatCompletionMessage::user_text(steward::rescue_user_prompt(title, missed, text)),
    ];

    let cancel = CancelToken::new();
    *state.steward.inflight.lock().unwrap_or_else(PoisonError::into_inner) = Some(cancel.clone());
    {
        let mut ledger = state.steward.ledger();
        let today = now_secs() / 86_400;
        if ledger.day != today {
            ledger.day = today;
            ledger.llm_calls = 0;
        }
        ledger.llm_calls += 1;
    }
    let watcher = {
        let (state, cancel) = (Arc::clone(state), cancel.clone());
        tokio::spawn(async move {
            while !cancel.is_cancelled() {
                tokio::time::sleep(YIELD_POLL).await;
                if state.is_generating() || state.cast_sight.status().status == SightStatus::Analyzing {
                    cancel.cancel();
                }
            }
        })
    };
    let reply = client.stream_chat_completion(&messages, &[], &cancel, |_| {}).await;
    watcher.abort();
    *state.steward.inflight.lock().unwrap_or_else(PoisonError::into_inner) = None;
    reply.map(|r| steward::parse_cards(&r.content)).unwrap_or_default()
}

/// A strong quiz: link the best next lesson, or leave a prompt that asks for one.
/// Repair Lab: a wrong belief the learner keeps repeating on this lesson replaces the hint with a
/// teach-back session aimed at that belief. Zero-model; the most repeated belief wins.
fn repair_lab(db: &DidactumDb, explainer_id: &str) {
    let Ok(open) = db.list_open_misconceptions(Some(explainer_id)) else {
        return;
    };
    if let Some(m) = open.iter().find(|m| m.hits >= steward::REPAIR_AT) {
        store_hint(db, &m.explainer_id, "repair", &steward::repair_starter(&m.concept, &m.wrong_belief));
    }
}

fn frontier(db: &DidactumDb, explainer_id: &str) {
    let Ok(detail) = db.get_explainer(explainer_id) else {
        return;
    };
    if let Some(next) = detail.links.iter().find(|l| l.relation == LinkRelation::NextStep) {
        store_hint(db, &detail.summary.id, "frontier", &format!("Move on to {}.", next.target_title));
        return;
    }
    weave_related(db, &detail.summary.id);
    if let Ok(fresh) = db.get_explainer(&detail.summary.id) {
        if let Some(link) = fresh.links.iter().find(|l| l.relation == LinkRelation::Related && l.target_mastery < 0.9) {
            let _ = db.link_explainers(&fresh.summary.id, &link.target_id, LinkRelation::NextStep);
            store_hint(db, &fresh.summary.id, "frontier", &format!("Move on to {}.", link.target_title));
            return;
        }
    }
    store_hint(db, &detail.summary.id, "frontier", &steward::frontier_starter(&detail.summary.title));
}

/// Records a quiz score and refreshes the level and answer length it suggests. A bracket the
/// learner edited (anything but its default) is never suggested over.
fn calibrate(db: &DidactumDb, score: f64) {
    let stored = crate::tutor_host::load_learner_profile(db);
    let defaults = protocol::LearnerProfile::default();
    let mut calibration = load_calibration(db);
    calibration.record(score, stored.level == defaults.level, stored.answer_length == defaults.answer_length);
    if let Ok(value) = serde_json::to_value(&calibration) {
        let _ = db.set_setting(SETTING_CALIBRATION, &value);
    }
}

pub fn load_calibration(db: &DidactumDb) -> Calibration {
    db.get_setting(SETTING_CALIBRATION)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// The profile the tutor reads: stored brackets, with calibrated level and answer length filling
/// only the fields the learner left at their defaults. Never written back.
pub fn effective_profile(db: &DidactumDb) -> protocol::LearnerProfile {
    let mut profile = crate::tutor_host::load_learner_profile(db);
    let defaults = protocol::LearnerProfile::default();
    let calibration = load_calibration(db);
    if let Some(level) = calibration.level.filter(|_| profile.level == defaults.level) {
        profile.level = level;
    }
    if let Some(length) = calibration.answer_length.filter(|_| profile.answer_length == defaults.answer_length) {
        profile.answer_length = length;
    }
    profile
}

/// After a card is rated: a card that keeps lapsing earns a companion.
pub fn after_rating(state: &Arc<AppState>, card: &protocol::Flashcard, rating: protocol::FlashcardRating) {
    if rating == protocol::FlashcardRating::Again && card.lapses >= LAPSE_AT {
        state.steward.submit(
            state,
            Job::Lapse { explainer_id: card.explainer_id.clone(), front: card.front.clone(), back: card.back.clone() },
        );
    }
}
