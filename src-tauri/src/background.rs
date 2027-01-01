//! The one runner for background local-model work (Cast Sight, Cast recaps, Steward cards). Every
//! call goes to the local engine at background priority without a thinking pass, and is dropped the moment the
//! machine is wanted elsewhere.

use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::watch;
use tutor::{CancelToken, ChatCompletionMessage, InklingClient, InklingClientConfig, TutorError};

use crate::state::AppState;

const YIELD_POLL: Duration = Duration::from_millis(250);

/// The local model a background job talks to.
#[derive(Clone)]
pub(crate) struct Endpoint {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

impl Endpoint {
    /// The running local engine and its active model, if there is one.
    pub fn local(state: &AppState) -> Option<Self> {
        Some(Self {
            base_url: state.local_engine.base_url()?,
            api_key: state.local_engine.api_key().unwrap_or_default(),
            model: state.resolve_active_model()?,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Job {
    pub affinity_key: &'static str,
    pub max_tokens: u32,
    pub temperature: f32,
}

/// When a job must give the machine back: a tutor turn starts or is running, or `busy` says so.
pub(crate) struct YieldSignal {
    turns: watch::Receiver<u64>,
    busy: Box<dyn Fn() -> bool + Send + Sync>,
}

impl YieldSignal {
    pub fn tutor_turns(state: &Arc<AppState>) -> Self {
        Self::when(state, |_| false)
    }

    #[cfg(test)]
    pub fn never() -> Self {
        Self { turns: watch::channel(0).1, busy: Box::new(|| false) }
    }

    /// Also yields while `also` holds.
    pub fn when(state: &Arc<AppState>, also: fn(&AppState) -> bool) -> Self {
        let weak: Weak<AppState> = Arc::downgrade(state);
        Self {
            turns: state.turn_started.subscribe(),
            busy: Box::new(move || weak.upgrade().is_some_and(|st| st.is_generating() || st.tasks.is_running() || also(&st))),
        }
    }

    /// Resolves as soon as the job must yield.
    async fn raised(&mut self) {
        while !(self.busy)() {
            tokio::select! {
                Ok(()) = self.turns.changed() => return,
                () = tokio::time::sleep(YIELD_POLL) => {}
            }
        }
    }

    /// Resolves once nothing wants the machine.
    pub async fn idle(&self) {
        while (self.busy)() {
            tokio::time::sleep(YIELD_POLL).await;
        }
    }
}

/// One completion. Yielding drops the request and reports [`TutorError::Cancelled`].
pub(crate) async fn complete(
    endpoint: &Endpoint,
    job: Job,
    messages: &[ChatCompletionMessage],
    signal: &mut YieldSignal,
    cancel: &CancelToken,
) -> Result<String, TutorError> {
    let mut config = InklingClientConfig::new(&endpoint.base_url, &endpoint.api_key, &endpoint.model)
        .with_thinking(false)
        .with_priority("background")
        .unattended()
        .with_affinity_key(job.affinity_key);
    config.max_tokens = job.max_tokens;
    config.temperature = job.temperature;
    let client = InklingClient::new(config);
    tokio::select! {
        biased;
        () = signal.raised() => Err(TutorError::Cancelled),
        reply = client.stream_chat_completion(messages, &[], cancel, |_| {}) => Ok(reply?.content),
    }
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;
