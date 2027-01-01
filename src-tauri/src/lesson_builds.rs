//! Runs background lesson builds. The `lesson_builds` table is the only record of them; this
//! holds what exists only while one runs: its stop switch, the tutor's mid-draft changes and
//! its live progress.
//!
//! The `running` lock is held across every step that reads a build's state and acts on it
//! (claim, steer, start of save, cancel, end of run), so none of those can interleave.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use db::{BuildMade, BuildPatch, BuildRow, Enqueued, NewBuild, MAX_OPEN_BUILDS};
use protocol::types::{BuildState, LessonBuildView};
use protocol::ApiError;
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinSet};
use tutor::{
    BuildControl, BuildError, BuildInput, BuildNote, BuildOutcome, BuildPhase, BuildReceipt,
    BuildRequest, CancelToken, InklingClient, InklingClientConfig, LessonBuilderAgent,
    ProcessedAttachment, SaveGate, TutorHost,
};

use crate::cli_sandbox::CliProvider;
use crate::commands::{EngineBackend, EngineSurface};
use crate::profiles::ActiveProfile;
use crate::state::{AppEvent, AppState, LibraryChangedPayload};
use crate::tutor_host::AppTutorHost;

/// Pauses before trying again after the server failed; then the build fails.
const FAULT_BACKOFF_MS: [i64; 3] = [2_000, 10_000, 30_000];
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
const POLL: Duration = Duration::from_secs(5);
/// How long a chat reply may show nothing before a build on the same server steps aside.
const GIVE_WAY_CUSTOM_MS: u64 = 8_000;
const GIVE_WAY_LOCAL_MS: u64 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    Learner,
    GiveWay,
    /// Profile switch or shutdown: the row stays as it is and is recovered later.
    Pause,
}

#[derive(Debug, Clone, Default)]
struct Progress {
    phase: Option<BuildPhase>,
    outline: Vec<String>,
    items: u32,
}

#[derive(Clone)]
struct Running {
    cancel: CancelToken,
    why: Arc<Mutex<Option<StopReason>>>,
    steer_notes: Arc<Mutex<Vec<String>>>,
    progress: Progress,
    conversation_id: String,
    /// The model server it writes on, once resolved.
    base_url: Option<String>,
    may_give_way: bool,
}

impl Running {
    fn stop(&self, why: StopReason) {
        lock(&self.why).get_or_insert(why);
        self.cancel.cancel();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub struct LessonBuilds {
    wake: Arc<Notify>,
    started: AtomicBool,
    paused: AtomicBool,
    profile_epoch: AtomicU64,
    tick: AtomicU64,
    running: Mutex<HashMap<String, Running>>,
    /// The files of the turn that asked, so Cast frames and ink survive until the build runs.
    inputs: Mutex<HashMap<String, Vec<ProcessedAttachment>>>,
    /// Test override for both give-way thresholds; 0 is off.
    give_way_ms: AtomicU64,
}

/// Stops the watch on a chat reply as soon as it shows anything, or ends.
pub struct ChatWait(Option<AbortHandle>);

impl ChatWait {
    pub fn answered(&mut self) {
        if let Some(watch) = self.0.take() {
            watch.abort();
        }
    }
}

impl Drop for ChatWait {
    fn drop(&mut self) {
        self.answered();
    }
}

fn internal(err: db::DbError) -> String {
    tracing::warn!(error = %err, "lesson build storage failed");
    "The build could not be saved. Try again.".to_string()
}

impl LessonBuilds {
    /// Starts the scheduler. Safe to call again.
    pub fn start(&self, state: &Arc<AppState>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        tauri::async_runtime::spawn(schedule(Arc::downgrade(state), Arc::clone(&self.wake)));
    }

    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub fn running_count(&self) -> usize {
        lock(&self.running).len()
    }

    pub fn set_give_way_after(&self, after: Duration) {
        self.give_way_ms.store(
            u64::try_from(after.as_millis()).unwrap_or(u64::MAX),
            Ordering::SeqCst,
        );
    }

    /// Stops every run and claims nothing until [`Self::resume`].
    pub fn pause_all(&self) {
        let running = lock(&self.running);
        self.paused.store(true, Ordering::SeqCst);
        for run in running.values() {
            run.stop(StopReason::Pause);
        }
    }

    pub fn resume(&self) {
        self.profile_epoch.fetch_add(1, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.wake();
    }

    fn view(&self, row: &BuildRow, running: &HashMap<String, Running>) -> LessonBuildView {
        let live = running
            .get(&row.id)
            .filter(|_| row.state.is_open() && row.state != BuildState::Queued)
            .map(|r| r.progress.clone())
            .unwrap_or_default();
        LessonBuildView {
            id: row.id.clone(),
            conversation_id: row.conversation_id.clone(),
            message_id: row.message_id.clone(),
            kind: row.kind.clone(),
            title: row.title.clone(),
            state: row.state,
            explainer_id: row.explainer_id.clone(),
            version: row.version,
            is_update: row.update_ref.is_some(),
            summary: row.summary.clone(),
            retryable: row.state == BuildState::Failed,
            started_ms: row.started_ms,
            phase: live.phase.map(|p| p.as_str().to_string()),
            outline: live.outline,
            items: live.items,
            rev: row.rev,
            tick: self.tick.fetch_add(1, Ordering::SeqCst),
        }
    }

    /// Tells the UI, while the build's learner is the one in front of it.
    fn publish(
        &self,
        state: &AppState,
        profile_id: &str,
        row: &BuildRow,
        running: &HashMap<String, Running>,
    ) {
        if state.active_profile_id() == profile_id {
            state.emit(AppEvent::LessonBuild(self.view(row, running)));
        }
    }

    pub fn list(
        &self,
        state: &AppState,
        conversation_id: &str,
    ) -> Result<Vec<LessonBuildView>, ApiError> {
        let running = lock(&self.running);
        Ok(state
            .db()
            .list_builds(conversation_id)?
            .iter()
            .map(|row| self.view(row, &running))
            .collect())
    }

    /// Queues a brief, or folds it into the build it names.
    pub fn enqueue(
        &self,
        state: &Arc<AppState>,
        profile: &ActiveProfile,
        conversation_id: &str,
        mut request: BuildRequest,
        attachments: &[ProcessedAttachment],
    ) -> Result<BuildReceipt, String> {
        self.start(state);
        let db = &profile.db;
        let running = lock(&self.running);
        if let Some(id) = request.update.clone().filter(|u| u.starts_with("bld_")) {
            let parent = db
                .get_build(&id)
                .map_err(internal)?
                .filter(|b| b.conversation_id == conversation_id)
                .ok_or_else(|| format!("There is no build \"{id}\" in this chat."))?;
            let more = request.as_change();
            match parent.state {
                BuildState::Queued => {
                    if let Some(row) = db
                        .extend_build_brief(&id, BuildState::Queued, &more)
                        .map_err(internal)?
                    {
                        self.publish(state, &profile.id, &row, &running);
                        return Ok(BuildReceipt::Changed { id });
                    }
                }
                BuildState::Building => {
                    if db
                        .extend_build_brief(&id, BuildState::Building, &more)
                        .map_err(internal)?
                        .is_some()
                    {
                        if let Some(run) = running.get(&id) {
                            lock(&run.steer_notes).push(more);
                        }
                        return Ok(BuildReceipt::Steered { id });
                    }
                }
                // Too late for this draft: one follow-up takes every further change.
                BuildState::Saving => {
                    if let Some(child) = db.queued_update_of(&id).map_err(internal)? {
                        if db
                            .extend_build_brief(&child.id, BuildState::Queued, &more)
                            .map_err(internal)?
                            .is_some()
                        {
                            return Ok(BuildReceipt::Changed { id: child.id });
                        }
                    }
                }
                BuildState::Done => request.update = parent.explainer_id,
                // Claiming it drops the ref and keeps the brief that never landed.
                BuildState::Failed | BuildState::Cancelled => {}
            }
        }
        let new = NewBuild {
            conversation_id: conversation_id.to_string(),
            kind: request.kind.clone(),
            title: request.title.clone(),
            brief: request.brief.clone(),
            request_json: serde_json::to_string(&request).map_err(|e| e.to_string())?,
            update_ref: request.update.clone(),
            source_ref: request.source.clone(),
        };
        match db.insert_build(new).map_err(internal)? {
            Enqueued::Queued(row) => {
                if !attachments.is_empty() {
                    lock(&self.inputs).insert(row.id.clone(), attachments.to_vec());
                }
                self.publish(state, &profile.id, &row, &running);
                self.wake();
                Ok(BuildReceipt::Queued { id: row.id })
            }
            Enqueued::Already(row) => Ok(BuildReceipt::AlreadyBuilding { id: row.id }),
            Enqueued::Full => Err(format!(
                "{MAX_OPEN_BUILDS} things are already being built here. Wait for one, or cancel one."
            )),
        }
    }

    /// Stops a build that has not started to save. Later than that, returns it as it is.
    pub fn cancel(
        &self,
        state: &AppState,
        profile: &ActiveProfile,
        id: &str,
    ) -> Result<LessonBuildView, ApiError> {
        let running = lock(&self.running);
        let cancelled = profile.db.move_build(
            id,
            &[BuildState::Queued, BuildState::Building],
            BuildState::Cancelled,
            BuildPatch::default(),
        )?;
        let row = match cancelled {
            Some(row) => {
                if let Some(run) = running.get(id) {
                    run.stop(StopReason::Learner);
                }
                lock(&self.inputs).remove(id);
                self.publish(state, &profile.id, &row, &running);
                self.wake();
                row
            }
            None => profile
                .db
                .get_build(id)?
                .ok_or_else(|| ApiError::not_found("That build no longer exists."))?,
        };
        Ok(self.view(&row, &running))
    }

    pub fn retry(&self, state: &Arc<AppState>, id: &str) -> Result<LessonBuildView, ApiError> {
        self.start(state);
        let profile = state.profiles.active();
        let running = lock(&self.running);
        let row = match profile.db.retry_build(id)? {
            Some(row) => {
                self.publish(state, &profile.id, &row, &running);
                self.wake();
                row
            }
            None => profile
                .db
                .get_build(id)?
                .ok_or_else(|| ApiError::not_found("That build no longer exists."))?,
        };
        Ok(self.view(&row, &running))
    }

    /// Before a chat is deleted: nothing more is written for it. The UI hears now, because a
    /// purge takes the rows with it.
    pub fn cancel_conversation(&self, state: &AppState, conversation_id: &str) {
        let running = lock(&self.running);
        for run in running
            .values()
            .filter(|r| r.conversation_id == conversation_id)
        {
            run.stop(StopReason::Learner);
        }
        let profile = state.profiles.active();
        match profile.db.cancel_conversation_builds(conversation_id) {
            Ok(rows) => {
                let mut inputs = lock(&self.inputs);
                for row in rows {
                    inputs.remove(&row.id);
                    self.publish(state, &profile.id, &row, &running);
                }
            }
            Err(err) => tracing::warn!(error = %err, "could not cancel the chat's builds"),
        }
    }

    /// What `[BUILDS]` lists for one chat.
    pub fn notes(&self, profile: &ActiveProfile, conversation_id: &str) -> Vec<BuildNote> {
        let running = lock(&self.running);
        let rows = match profile.db.open_and_untold_builds(conversation_id) {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(error = %err, "could not list the chat's builds");
                return Vec::new();
            }
        };
        let now = protocol::clock::now_millis();
        rows.into_iter()
            .map(|row| {
                let live = running
                    .get(&row.id)
                    .map(|r| r.progress.clone())
                    .unwrap_or_default();
                BuildNote {
                    age_secs: u64::try_from((now - row.created_ms) / 1000).unwrap_or(0),
                    phase: live.phase,
                    outline: live.outline,
                    id: row.id,
                    kind: row.kind,
                    title: row.title,
                    state: row.state,
                    explainer_id: row.explainer_id,
                    summary: row.summary,
                }
            })
            .collect()
    }

    /// The reply that asked for these builds is saved: hang their cards on it.
    pub fn reply_saved(
        &self,
        state: &AppState,
        profile: &ActiveProfile,
        build_ids: &[String],
        message_id: &str,
    ) {
        let running = lock(&self.running);
        match profile.db.link_builds(build_ids, message_id) {
            Ok(rows) => {
                for row in rows {
                    self.publish(state, &profile.id, &row, &running);
                }
            }
            Err(err) => tracing::warn!(error = %err, "could not link builds to their reply"),
        }
        self.wake();
    }

    /// A chat request just went to `base_url`. If it shows nothing for long enough, a build
    /// writing on the same server is stopped and queued again, once per build.
    pub fn watch_chat(&self, state: &Arc<AppState>, base_url: &str, custom: bool) -> ChatWait {
        let after = match self.give_way_ms.load(Ordering::SeqCst) {
            0 if custom => GIVE_WAY_CUSTOM_MS,
            0 => GIVE_WAY_LOCAL_MS,
            ms => ms,
        };
        let state = Arc::downgrade(state);
        let base_url = base_url.to_string();
        let watch = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(after)).await;
            let Some(state) = state.upgrade() else { return };
            let running = lock(&state.builds.running);
            for run in running.values().filter(|r| {
                r.may_give_way
                    && r.progress.phase != Some(BuildPhase::Checking)
                    && r.base_url.as_deref() == Some(base_url.as_str())
            }) {
                run.stop(StopReason::GiveWay);
            }
        });
        ChatWait(Some(watch.abort_handle()))
    }

    /// Claims the next build that may run and registers it in one step.
    fn claim(&self, state: &AppState) -> Option<(ActiveProfile, BuildRow, Running)> {
        let mut running = lock(&self.running);
        if self.paused.load(Ordering::SeqCst) {
            return None;
        }
        let profile = state.profiles.active();
        let busy = || -> HashSet<String> { lock(&state.active_turns).keys().cloned().collect() };
        let row = match profile
            .db
            .claim_next_build(protocol::clock::now_millis(), busy)
        {
            Ok(row) => row?,
            Err(err) => {
                tracing::warn!(error = %err, "could not claim a lesson build");
                return None;
            }
        };
        let run = Running {
            cancel: CancelToken::new(),
            why: Arc::default(),
            steer_notes: Arc::default(),
            progress: Progress::default(),
            conversation_id: row.conversation_id.clone(),
            base_url: None,
            may_give_way: !row.gave_way,
        };
        running.insert(row.id.clone(), run.clone());
        self.publish(state, &profile.id, &row, &running);
        Some((profile, row, run))
    }
}

/// One task owns claiming, joining and profile changes, so they never overlap.
async fn schedule(state: Weak<AppState>, wake: Arc<Notify>) {
    let mut runs = JoinSet::new();
    let mut recovered = None;
    loop {
        {
            let Some(state) = state.upgrade() else { break };
            let builds = &state.builds;
            let epoch = builds.profile_epoch.load(Ordering::SeqCst);
            if recovered != Some(epoch) && !builds.paused.load(Ordering::SeqCst) {
                while runs.join_next().await.is_some() {}
                if let Err(err) = state.db().recover_builds() {
                    tracing::warn!(error = %err, "could not recover lesson builds");
                }
                recovered = Some(epoch);
            }
            let cap = match state.get_settings() {
                Ok(s) if s.engine_provider == crate::agy::PROVIDER_AGY => 2,
                Ok(s) if s.engine_provider == crate::claude_cli::PROVIDER_CLAUDE => 2,
                _ => 1,
            };
            while runs.len() < cap {
                let Some((profile, row, run)) = builds.claim(&state) else {
                    break;
                };
                runs.spawn(run_one(Arc::clone(&state), profile, row, run));
            }
        }
        tokio::select! {
            () = wake.notified() => {}
            Some(_) = runs.join_next(), if !runs.is_empty() => {}
            () = tokio::time::sleep(POLL) => {}
        }
    }
}

/// The builder's view of one running build.
struct Control {
    state: Arc<AppState>,
    profile: ActiveProfile,
    id: String,
    run: Running,
    shown: Mutex<(Option<BuildPhase>, Instant)>,
}

impl Control {
    fn set_progress(&self, running: &mut HashMap<String, Running>, progress: Progress) {
        if let Some(run) = running.get_mut(&self.id) {
            run.progress = progress;
        }
    }

    fn publish(&self, row: &BuildRow, running: &HashMap<String, Running>) {
        self.state
            .builds
            .publish(&self.state, &self.profile.id, row, running);
    }

    fn move_to(&self, from: BuildState, to: BuildState, patch: BuildPatch) -> Option<BuildRow> {
        self.profile
            .db
            .move_build(&self.id, &[from], to, patch)
            .unwrap_or_else(|err| {
                tracing::warn!(error = %err, "could not move a lesson build");
                None
            })
    }
}

impl BuildControl for Control {
    fn take_steer(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.run.steer_notes))
    }

    fn begin_save(&self, accept_steer: bool) -> SaveGate {
        let mut running = lock(&self.state.builds.running);
        if self.run.cancel.is_cancelled() {
            return SaveGate::Stopped;
        }
        if accept_steer {
            let notes = self.take_steer();
            if !notes.is_empty() {
                return SaveGate::Steer(notes);
            }
        }
        match self.move_to(
            BuildState::Building,
            BuildState::Saving,
            BuildPatch::default(),
        ) {
            Some(row) => {
                let mut progress = running
                    .get(&self.id)
                    .map(|r| r.progress.clone())
                    .unwrap_or_default();
                progress.phase = Some(BuildPhase::Checking);
                self.set_progress(&mut running, progress);
                self.publish(&row, &running);
                SaveGate::Go
            }
            None => SaveGate::Stopped,
        }
    }

    fn save_refused(&self, error: &str) -> bool {
        let mut running = lock(&self.state.builds.running);
        let patch = BuildPatch {
            refused: true,
            error: Some(error.to_string()),
            ..BuildPatch::default()
        };
        match self.move_to(BuildState::Saving, BuildState::Building, patch) {
            Some(row) => {
                if let Some(run) = running.get_mut(&self.id) {
                    run.progress.phase = Some(BuildPhase::Drafting);
                }
                self.publish(&row, &running);
                true
            }
            None => false,
        }
    }

    fn progress(&self, phase: BuildPhase, outline: &[String], items: u32) {
        let mut running = lock(&self.state.builds.running);
        self.set_progress(
            &mut running,
            Progress {
                phase: Some(phase),
                outline: outline.to_vec(),
                items,
            },
        );
        let mut shown = lock(&self.shown);
        if shown.0 == Some(phase) && shown.1.elapsed() < PROGRESS_EVERY {
            return;
        }
        *shown = (Some(phase), Instant::now());
        if let Ok(Some(row)) = self.profile.db.get_build(&self.id) {
            if row.state.is_open() {
                self.publish(&row, &running);
            }
        }
    }
}

/// Takes the run out of the table even if it panics, so its slot and `is_busy` free up.
struct Registered<'a>(&'a LessonBuilds, String, CancelToken);

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        let mut running = lock(&self.0.running);
        if running
            .get(&self.1)
            .is_some_and(|r| r.cancel.same_as(&self.2))
        {
            running.remove(&self.1);
        }
    }
}

struct Attempt {
    outcome: Result<BuildOutcome, BuildError>,
    request: BuildRequest,
}

async fn run_one(state: Arc<AppState>, profile: ActiveProfile, row: BuildRow, run: Running) {
    let registered = Registered(&state.builds, row.id.clone(), run.cancel.clone());
    let control = Control {
        state: Arc::clone(&state),
        profile: profile.clone(),
        id: row.id.clone(),
        run: run.clone(),
        shown: Mutex::new((None, Instant::now())),
    };
    // The row, not the stored request, holds what claiming and steering settled.
    let mut request: BuildRequest = serde_json::from_str(&row.request_json).unwrap_or_default();
    request.kind = row.kind.clone();
    request.title = row.title.clone();
    request.brief = row.brief.clone();
    request.update = row.update_ref.clone();
    request.source = row.source_ref.clone();

    let outcome = attempt(&state, &profile, &row, request.clone(), &control).await;
    end(&state, &profile, &row, &run, Attempt { outcome, request });
    drop(registered);
    state.builds.wake();
}

async fn attempt(
    state: &Arc<AppState>,
    profile: &ActiveProfile,
    row: &BuildRow,
    request: BuildRequest,
    control: &Control,
) -> Result<BuildOutcome, BuildError> {
    let cancel = control.run.cancel.clone();
    let server = |message: String| BuildError::Server(tutor::TutorError::Host(message));

    // Resolved now, not when queued, so a model switch in between just works.
    let settings = state.get_settings().map_err(|e| server(e.message))?;
    let backend = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(BuildError::Cancelled),
        backend = crate::commands::resolve_engine_backend(state, &settings, EngineSurface::Chat) => {
            backend.map_err(|e| server(e.message))?
        }
    };
    let supports_vision = crate::commands::backend_supports_vision(&backend);
    let (model, base_url) = match &backend {
        EngineBackend::LocalEngine {
            model, base_url, ..
        }
        | EngineBackend::Custom {
            model, base_url, ..
        } => (model.clone(), Some(base_url.clone())),
        EngineBackend::Cli(cli) => match cli.provider {
            CliProvider::Agy => (cli.model.clone(), None),
            CliProvider::Claude => (format!("claude:{}", cli.model), None),
        },
    };
    if let Some(run) = lock(&state.builds.running).get_mut(&row.id) {
        run.base_url = base_url;
    }
    let thinking = settings.thinking_enabled;
    let host = AppTutorHost::for_profile(Arc::clone(state), profile.clone())
        .for_conversation(row.conversation_id.clone())
        .for_model(model, thinking)
        .with_sources(request.source_refs.clone())
        .quiet();

    let read = |id: Option<&String>| {
        let id = id.cloned();
        let host = &host;
        async move {
            match id {
                Some(id) => host.get_explainer(&id).await.map(Some),
                None => Ok(None),
            }
        }
    };
    let refused = |e: tutor::TutorError| BuildError::Refused(e.to_string());
    // Bound first so the lock is not held across the rebuild below.
    let held = lock(&state.builds.inputs).get(&row.id).cloned();
    let attachments = match held {
        Some(held) => held,
        // After a restart only the stored files are left.
        None => {
            let records: Vec<_> = request
                .attachment_ids
                .iter()
                .filter_map(|id| profile.db.get_attachment(id).ok())
                .collect();
            crate::commands::build_processed_attachments(
                state,
                &profile.blobs,
                &records,
                supports_vision,
            )
            .await
        }
    };
    let input = BuildInput {
        recent: profile
            .db
            .list_messages(&row.conversation_id)
            .map_err(|e| server(e.to_string()))?,
        attachments,
        base: read(request.update.as_ref()).await.map_err(refused)?,
        source: read(request.source.as_ref()).await.map_err(refused)?,
        outline: host
            .list_library_outline()
            .await
            .map_err(BuildError::Server)?,
        profile: host.get_learner_profile().await.map_err(server)?,
        related: tutor::related_in_library(&host, &request).await,
        request,
    };

    match backend {
        EngineBackend::LocalEngine {
            base_url,
            api_key,
            model,
        } => {
            let recovery = crate::commands::local_engine_recovery(state, model.clone());
            let config = InklingClientConfig::new(base_url, api_key, model)
                .with_affinity_key("didactum-build")
                .unattended()
                .with_thinking(thinking);
            LessonBuilderAgent::new(InklingClient::new(config))
                .with_endpoint_recovery(recovery)
                .run(&input, &host, control, &cancel)
                .await
        }
        EngineBackend::Custom {
            base_url,
            api_key,
            model,
        } => {
            let config = InklingClientConfig::new(base_url, api_key, model)
                .generic_openai()
                .unattended()
                .with_thinking(thinking);
            LessonBuilderAgent::new(InklingClient::new(config))
                .run(&input, &host, control, &cancel)
                .await
        }
        EngineBackend::Cli(cli) => {
            let stop = cancel.clone();
            tutor::run_external_builder_agent(
                &input,
                &host,
                control,
                &cancel,
                |system, user, images, on_event| {
                    let state = Arc::clone(state);
                    // Nothing that reaches the learner's screen: this runs behind the chat.
                    let cli = crate::commands::CliTurnConfig {
                        allow_mcp: false,
                        ..cli.clone()
                    };
                    let stop = stop.clone();
                    async move {
                        crate::commands::run_cli_provider_turn(
                            &state, cli, system, user, images, stop, on_event,
                        )
                        .await
                    }
                },
            )
            .await
        }
    }
}

/// Records how a run ended.
fn end(state: &AppState, profile: &ActiveProfile, row: &BuildRow, run: &Running, done: Attempt) {
    let builds = &state.builds;
    let running = lock(&builds.running);
    let open = [BuildState::Building, BuildState::Saving];
    let requeue_or_fail = |to: BuildState, patch: BuildPatch| match profile
        .db
        .move_build(&row.id, &open, to, patch)
    {
        Ok(Some(row)) => {
            if !row.state.is_open() {
                lock(&builds.inputs).remove(&row.id);
            }
            builds.publish(state, &profile.id, &row, &running);
        }
        Ok(None) => {}
        Err(err) => tracing::warn!(error = %err, "could not record how a build ended"),
    };
    let why = *lock(&run.why);
    let outcome = match done.outcome {
        Ok(outcome) => outcome,
        // Whatever error the stop surfaced as, the stop is what happened.
        Err(_) if why == Some(StopReason::GiveWay) => {
            let patch = BuildPatch {
                gave_way: true,
                ..BuildPatch::default()
            };
            return requeue_or_fail(BuildState::Queued, patch);
        }
        Err(_) if why.is_some() => return,
        Err(BuildError::Server(err)) => {
            let faults = profile
                .db
                .get_build(&row.id)
                .ok()
                .flatten()
                .map_or(0, |b| b.faults);
            let backoff = FAULT_BACKOFF_MS.get(faults as usize);
            tracing::warn!(build = %row.id, error = %err, "lesson build hit a server error");
            let to = if backoff.is_some() {
                BuildState::Queued
            } else {
                BuildState::Failed
            };
            let patch = BuildPatch {
                fault: true,
                not_before_ms: backoff.map(|ms| protocol::clock::now_millis() + ms),
                error: Some(err.to_string()),
                ..BuildPatch::default()
            };
            return requeue_or_fail(to, patch);
        }
        Err(err) => {
            tracing::warn!(build = %row.id, error = ?err, "lesson build failed");
            let patch = BuildPatch {
                error: Some(format!("{err:?}")),
                ..BuildPatch::default()
            };
            return requeue_or_fail(BuildState::Failed, patch);
        }
    };

    lock(&builds.inputs).remove(&row.id);
    let made = BuildMade {
        explainer_id: outcome.explainer_id,
        version: outcome.version,
        passive: outcome.passive,
        summary: Some(outcome.summary),
        expected_active: done.request.open_explainer_id.clone(),
    };
    let row = match profile.db.finish_build(&row.id, made) {
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(err) => {
            tracing::warn!(error = %err, "could not finish a lesson build");
            return requeue_or_fail(BuildState::Failed, BuildPatch::default());
        }
    };
    // The row is durable before any view hears of it.
    if state.active_profile_id() == profile.id {
        state.emit(AppEvent::LibraryChanged(LibraryChangedPayload {
            explainer_id: row.explainer_id.clone(),
            slug: row
                .explainer_id
                .as_deref()
                .and_then(|id| profile.db.get_explainer(id).ok())
                .map(|d| d.summary.slug),
            version: row.version,
            cast_recap: false,
            fresh: true,
            title: Some(row.title.clone()),
            kind: Some(row.kind.clone()),
            conversation_id: Some(row.conversation_id.clone()),
            build_id: Some(row.id.clone()),
        }));
        builds.publish(state, &profile.id, &row, &running);
    }
    if !outcome.unabsorbed_steer.is_empty() {
        follow_up(
            state,
            profile,
            &row,
            done.request,
            &outcome.unabsorbed_steer,
            &running,
        );
    }
}

/// Changes that came too late for a finished draft become its next version.
fn follow_up(
    state: &AppState,
    profile: &ActiveProfile,
    made: &BuildRow,
    mut request: BuildRequest,
    notes: &[String],
    running: &HashMap<String, Running>,
) {
    request.brief = notes.join("\n");
    request.update = made.explainer_id.clone();
    request.step = None;
    request.step_title = None;
    let Ok(request_json) = serde_json::to_string(&request) else {
        return;
    };
    let new = NewBuild {
        conversation_id: made.conversation_id.clone(),
        kind: made.kind.clone(),
        title: made.title.clone(),
        brief: request.brief,
        request_json,
        update_ref: request.update,
        source_ref: request.source,
    };
    let Ok(Enqueued::Queued(mut row)) = profile.db.insert_build(new) else {
        return;
    };
    if let Some(message_id) = made.message_id.as_deref() {
        if let Ok(mut linked) = profile
            .db
            .link_builds(std::slice::from_ref(&row.id), message_id)
        {
            row = linked.pop().unwrap_or(row);
        }
    }
    state.builds.publish(state, &profile.id, &row, running);
}
