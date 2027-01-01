//! Progress of a model download.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use protocol::InstallProgress;

use crate::error::LocalEngineError;

/// Receives model download progress.
pub type ProgressSink = Arc<dyn Fn(InstallProgress) + Send + Sync>;

pub(crate) fn emit(
    sink: &ProgressSink,
    stage: &str,
    message: impl Into<String>,
    bytes: Option<(u64, u64)>,
) {
    sink(InstallProgress {
        stage: stage.to_string(),
        message: message.into(),
        percent: bytes
            .filter(|(_, total)| *total > 0)
            .map(|(done, total)| (done as f64 / total as f64 * 100.0).min(100.0)),
        bytes_done: bytes.map(|(done, _)| done),
        bytes_total: bytes.map(|(_, total)| total),
        done: stage == "done",
        error: None,
    });
}

pub(crate) fn emit_error(sink: &ProgressSink, error: &LocalEngineError) {
    sink(InstallProgress {
        stage: "error".to_string(),
        message: error.to_string(),
        percent: None,
        bytes_done: None,
        bytes_total: None,
        done: true,
        error: Some(error.to_string()),
    });
}

pub(crate) fn emit_stopped(sink: &ProgressSink, stage: &str, message: impl Into<String>) {
    sink(InstallProgress {
        stage: stage.to_string(),
        message: message.into(),
        percent: None,
        bytes_done: None,
        bytes_total: None,
        done: true,
        error: None,
    });
}

/// Byte-progress callback that reports at most a thousand times.
pub(crate) fn byte_progress(
    sink: ProgressSink,
    stage: &'static str,
    message: String,
    total: u64,
) -> impl Fn(u64) + Send + Sync {
    let last = AtomicU64::new(u64::MAX);
    move |done| {
        let step = done.saturating_mul(1000) / total.max(1);
        if last.swap(step, Ordering::Relaxed) != step {
            emit(&sink, stage, message.clone(), Some((done, total)));
        }
    }
}
