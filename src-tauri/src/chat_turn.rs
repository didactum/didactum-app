//! One chat turn, from accepted to ended: whatever happens in between, the app hears how it
//! ended and the conversation is free again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use protocol::TutorStreamEvent;
use tutor::TutorError;

use crate::state::{ActiveTurn, AppEvent, AppState};

/// How often a turn that has nothing to show yet says it is still at work. The page gives a
/// silent turn up well after two of these.
const HEARTBEAT: Duration = Duration::from_secs(5);

const STOPPED_UNEXPECTEDLY: &str = "The reply stopped unexpectedly. Please try again.";

/// A failure in words for the person waiting, without what only a developer can use.
pub(crate) fn friendly_error(error: &TutorError) -> String {
    match error {
        TutorError::Timeout(_) => "The model stopped responding. Please try again.".into(),
        TutorError::Cancelled => error.to_string(),
        TutorError::Http(detail) if detail.starts_with("request to ") => {
            "The model server could not be reached. Please try again.".into()
        }
        other => other.to_string(),
    }
}

/// Keeps a conversation's place from before its turn waits for a model. Dropped, it lets the
/// conversation take the next message.
pub(crate) struct OpenTurn {
    state: Arc<AppState>,
    conversation_id: String,
    turn: ActiveTurn,
}

impl OpenTurn {
    pub(crate) fn register(state: &Arc<AppState>, conversation_id: &str, turn: ActiveTurn) -> Self {
        state.register_turn(conversation_id, turn.clone());
        Self { state: Arc::clone(state), conversation_id: conversation_id.to_string(), turn }
    }
}

impl Drop for OpenTurn {
    fn drop(&mut self) {
        self.state.finish_turn(&self.conversation_id, &self.turn.cancel);
        // A build held back for this turn may start now.
        self.state.builds.wake();
    }
}

/// Holds a turn open. Dropped, by a return or a panic, it ends the turn: an error is sent if
/// nothing else said how it ended, and the conversation takes the next message.
pub(crate) struct TurnGuard {
    /// Dropped last, after the ending is told.
    open: OpenTurn,
    ended: AtomicBool,
    heartbeat: tokio::task::AbortHandle,
}

impl TurnGuard {
    /// Call inside the runtime, once the turn was accepted.
    pub(crate) fn new(open: OpenTurn) -> Self {
        let (beating, id, turn) = (Arc::clone(&open.state), open.conversation_id.clone(), Arc::clone(&open.turn.turn_id));
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                let alive = TutorStreamEvent::Heartbeat { conversation_id: id.clone() };
                beating.emit(AppEvent::TutorEvent(alive, Some(Arc::clone(&turn))));
            }
        })
        .abort_handle();
        Self { open, ended: AtomicBool::new(false), heartbeat }
    }

    /// Send the page an event of this turn.
    pub(crate) fn emit(&self, event: TutorStreamEvent) {
        if matches!(event, TutorStreamEvent::Done { .. } | TutorStreamEvent::Error { .. }) {
            self.heartbeat.abort();
            self.ended.store(true, Ordering::SeqCst);
        }
        self.open.state.emit(AppEvent::TutorEvent(event, Some(Arc::clone(&self.open.turn.turn_id))));
    }

    pub(crate) fn fail(&self, message: String) {
        self.emit(TutorStreamEvent::Error { conversation_id: self.open.conversation_id.clone(), message });
    }

    /// The turn failed with `error`. What the engine already `said` about it is passed on.
    pub(crate) fn fail_with(&self, error: &TutorError, said: Option<TutorStreamEvent>) {
        match (error, said) {
            (TutorError::Timeout(_) | TutorError::Http(_), _) | (_, None) => self.fail(friendly_error(error)),
            (_, Some(event)) => self.emit(event),
        }
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.heartbeat.abort();
        if !self.ended.load(Ordering::SeqCst) {
            self.fail(STOPPED_UNEXPECTEDLY.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppStateConfig;
    use tutor::CancelToken;

    async fn open_turn() -> (tempfile::TempDir, Arc<AppState>, TurnGuard) {
        let dir = tempfile::tempdir().unwrap();
        let config = AppStateConfig {
            data_dir: dir.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            // Discard port: no model server.
            external_server_url: Some("http://127.0.0.1:9".into()),
            external_server_api_key: None,
            local_engine_binary_override: None,
        };
        let state = Arc::new(AppState::init(config).await.unwrap());
        let turn = ActiveTurn::new("turn-1", CancelToken::new());
        let guard = TurnGuard::new(OpenTurn::register(&state, "chat", turn));
        (dir, state, guard)
    }

    /// Every ending heard, as `(turn, message)`; an empty message is a `done`.
    fn endings(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>) -> Vec<(String, String)> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|event| match event {
                AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, turn) => Some((turn?.to_string(), message)),
                AppEvent::TutorEvent(TutorStreamEvent::Done { .. }, turn) => Some((turn?.to_string(), String::new())),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_turn_that_panics_still_ends_in_an_error_and_frees_the_conversation() {
        let (_dir, state, guard) = open_turn().await;
        let mut rx = state.event_tx.subscribe();
        let task = tokio::spawn(async move {
            let _guard = guard;
            panic!("a bug in the turn");
        });
        assert!(task.await.unwrap_err().is_panic());
        assert_eq!(endings(&mut rx), [("turn-1".to_string(), STOPPED_UNEXPECTEDLY.to_string())]);
        assert!(!state.has_active_turn("chat"));
        state.shutdown().await;
    }

    #[tokio::test]
    async fn a_failure_the_engine_said_nothing_about_is_still_told_once() {
        let (_dir, state, guard) = open_turn().await;
        let mut rx = state.event_tx.subscribe();
        guard.fail_with(&TutorError::Host("the disk is full".into()), None);
        drop(guard);
        let heard = endings(&mut rx);
        assert_eq!(heard.len(), 1, "{heard:?}");
        assert!(heard[0].1.contains("the disk is full"), "{heard:?}");
        state.shutdown().await;
    }
}
