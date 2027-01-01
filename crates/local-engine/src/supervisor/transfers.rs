//! Which models are being downloaded or deleted, so neither ever works on the other's files.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;

use crate::cleanup::model_ids_match;
use crate::download::Stop;
use crate::error::{LocalEngineError, Result};

#[derive(Default)]
pub(super) struct Transfers {
    /// Running downloads by lowercase repository id, each with its stop switch.
    active: HashMap<String, watch::Sender<Stop>>,
    /// Running deletions; `None` is every model.
    deleting: Vec<Option<String>>,
}

pub(super) type SharedTransfers = Arc<Mutex<Transfers>>;

fn lock(shared: &SharedTransfers) -> MutexGuard<'_, Transfers> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Transfers {
    /// Whether a running deletion covers `model`; `None` asks about every model.
    fn is_deleting(&self, model: Option<&str>) -> bool {
        self.deleting.iter().any(|held| match (held, model) {
            (Some(held), Some(model)) => model_ids_match(held, model),
            _ => true,
        })
    }
}

/// Stop the downloads of `target`, or all of them. Returns whether there was one.
pub(super) fn stop(shared: &SharedTransfers, target: Option<&str>, how: Stop) -> bool {
    stop_and_snapshot(shared, target, how).0
}

/// Stop matching downloads and return `(signalled, active_repos, is_deleting)` under one lock.
pub(super) fn stop_and_snapshot(
    shared: &SharedTransfers,
    target: Option<&str>,
    how: Stop,
) -> (bool, Vec<String>, bool) {
    let transfers = lock(shared);
    let mut signalled = false;
    for (repo, switch) in &transfers.active {
        if target.is_none_or(|target| model_ids_match(repo, target)) {
            signalled |= switch.send(how).is_ok();
        }
    }
    let active = transfers.active.keys().cloned().collect();
    let deleting = transfers.is_deleting(target);
    (signalled, active, deleting)
}

/// One download per repository at a time, and none of a model being deleted.
pub(super) struct Claim {
    transfers: SharedTransfers,
    repo_id: String,
    cancel_rx: watch::Receiver<Stop>,
}

impl Claim {
    pub(super) fn new(shared: &SharedTransfers, repo_id: &str) -> Result<Self> {
        let repo_id = repo_id.to_ascii_lowercase();
        let mut transfers = lock(shared);
        if transfers.active.contains_key(&repo_id) {
            return Err(LocalEngineError::Conflict(format!(
                "{repo_id} is already downloading"
            )));
        }
        if transfers.is_deleting(Some(&repo_id)) {
            return Err(LocalEngineError::Conflict(format!(
                "{repo_id} is being removed; try again in a moment"
            )));
        }
        let (tx, cancel_rx) = watch::channel(Stop::No);
        transfers.active.insert(repo_id.clone(), tx);
        drop(transfers);
        Ok(Self {
            transfers: Arc::clone(shared),
            repo_id,
            cancel_rx,
        })
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<Stop> {
        self.cancel_rx.clone()
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        lock(&self.transfers).active.remove(&self.repo_id);
    }
}

/// Keeps downloads away from what is being deleted, from before the engine stops until the
/// files are gone.
pub(super) struct DeleteHold {
    transfers: SharedTransfers,
    model: Option<String>,
}

impl DeleteHold {
    /// Hold `model`, or every model for `None`.
    pub(super) fn new(shared: &SharedTransfers, model: Option<&str>) -> Result<Self> {
        let mut transfers = lock(shared);
        let downloading = transfers
            .active
            .keys()
            .any(|repo| model.is_none_or(|model| model_ids_match(repo, model)));
        if downloading {
            return Err(LocalEngineError::Conflict(match model {
                Some(model) => format!("{model} is currently downloading"),
                None => "a model download is currently in progress".into(),
            }));
        }
        if transfers.is_deleting(model) {
            return Err(LocalEngineError::Conflict(
                "models are already being removed".into(),
            ));
        }
        let model = model.map(str::to_string);
        transfers.deleting.push(model.clone());
        drop(transfers);
        Ok(Self {
            transfers: Arc::clone(shared),
            model,
        })
    }
}

impl Drop for DeleteHold {
    fn drop(&mut self) {
        let mut transfers = lock(&self.transfers);
        // Holds never overlap, so an equal entry is this one.
        if let Some(at) = transfers.deleting.iter().position(|m| *m == self.model) {
            transfers.deleting.swap_remove(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::{LocalEngineConfig, LocalEngineSupervisor};

    #[test]
    fn a_deletion_and_a_download_of_the_same_model_never_overlap() {
        let shared = SharedTransfers::default();
        let conflicts = |result: Result<Claim>| matches!(result, Err(LocalEngineError::Conflict(_)));

        let all = DeleteHold::new(&shared, None).unwrap();
        assert!(conflicts(Claim::new(&shared, "org/Foo")));
        assert!(DeleteHold::new(&shared, Some("org/Foo")).is_err());
        drop(all);

        let one = DeleteHold::new(&shared, Some("org/Foo")).unwrap();
        assert!(conflicts(Claim::new(&shared, "ORG/foo")));
        let other = Claim::new(&shared, "other-org/Foo").expect("another owner's model is free");
        assert!(DeleteHold::new(&shared, None).is_err(), "a download blocks a clean-up");
        assert!(!stop(&shared, Some("third-org/Foo"), Stop::Cancel));
        assert_eq!(*other.subscribe().borrow(), Stop::No);
        assert!(stop(&shared, Some("Foo"), Stop::Cancel));
        assert_eq!(*other.subscribe().borrow(), Stop::Cancel);
        drop((one, other));

        assert!(Claim::new(&shared, "org/Foo").is_ok(), "both release on drop");
    }

    #[tokio::test]
    async fn a_download_started_while_everything_is_being_deleted_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let config = LocalEngineConfig::new(dir.path().join("base"), dir.path().join("models"));
        let supervisor = LocalEngineSupervisor::new(config);
        // Keeps the clean-up between its first check and the files.
        let gate = supervisor.inner.lifecycle.lock().await;
        let cleaner = supervisor.clone();
        let cleaning = tokio::spawn(async move { cleaner.delete_all_models().await });
        while !lock(&supervisor.inner.transfers).is_deleting(None) {
            tokio::task::yield_now().await;
        }

        let refused = supervisor.download_model("org/Foo", Arc::new(|_| {})).await;
        assert!(matches!(refused, Err(LocalEngineError::Conflict(_))), "{refused:?}");

        drop(gate);
        cleaning.await.unwrap().unwrap();
        assert!(Claim::new(&supervisor.inner.transfers, "org/Foo").is_ok());
    }
}
