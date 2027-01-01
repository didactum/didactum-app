//! Model downloads: through a connected server's admin API, or directly from
//! Hugging Face over plain HTTPS (what `HF_HUB_DISABLE_XET=1` gives you).

use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ::http::Method;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::catalog::validate_model_dir;
use crate::error::{LocalEngineError, Result};
use crate::hardware::free_disk_bytes;
use crate::http::{self, Failure, RetryPolicy, Server};
use crate::progress::{byte_progress, emit, ProgressSink};

pub(crate) const HF_ENDPOINT: &str = "https://huggingface.co";

/// How long a server's download task may go without a new byte before it is given up on.
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Every page of a repository listing together, retries included.
const LISTING_TIMEOUT: Duration = Duration::from_secs(120);

/// Split an `owner/name` repository id, rejecting anything that could leave the
/// models folder or change the request URL.
pub(crate) fn split_repo_id(repo_id: &str) -> Result<(&str, &str)> {
    let part_ok = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    repo_id
        .split_once('/')
        .filter(|(owner, name)| part_ok(owner) && part_ok(name))
        .ok_or_else(|| {
            LocalEngineError::InvalidInput(format!("'{repo_id}' is not an owner/name repository id"))
        })
}

struct RepoFile {
    path: String,
    size: u64,
    sha256: Option<String>,
}

/// What a running download was told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    No,
    /// Keep what is here; the next attempt goes on from it.
    Pause,
    /// Throw it away.
    Cancel,
}

fn stopped(cancel: &watch::Receiver<Stop>) -> bool {
    *cancel.borrow() != Stop::No
}

fn stop_error(cancel: &watch::Receiver<Stop>) -> LocalEngineError {
    match *cancel.borrow() {
        Stop::Pause => LocalEngineError::Paused("Download paused".into()),
        _ => LocalEngineError::Cancelled("Download cancelled".into()),
    }
}

/// Resolves as soon as the download is told to stop.
async fn wait_cancelled(cancel: &mut watch::Receiver<Stop>) {
    if stopped(cancel) {
        return;
    }
    while cancel.changed().await.is_ok() {
        if stopped(cancel) {
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Download a repository into `models_dir/owner/name`. Work happens in a hidden
/// folder, resumes across attempts and is moved into place only when complete.
/// Each file retries per `file_retry`; each metadata request per `metadata_retry`.
pub(crate) async fn direct(
    endpoint: &str,
    repo_id: &str,
    models_dir: &Path,
    progress: &ProgressSink,
    file_retry: &RetryPolicy,
    metadata_retry: &RetryPolicy,
    mut cancel: watch::Receiver<Stop>,
) -> Result<()> {
    let (owner, name) = split_repo_id(repo_id)?;
    let endpoint = endpoint.trim_end_matches('/');
    let destination = models_dir.join(owner).join(name);
    let staging = models_dir
        .join(".downloads")
        .join(format!("{owner}--{name}"));
    let told = cancel.clone();
    let abort = || {
        if *told.borrow() != Stop::Pause {
            discard_staging(&staging);
        }
        Err(stop_error(&told))
    };
    if stopped(&cancel) {
        return abort();
    }
    emit(progress, "resolving", format!("Looking up {repo_id}"), None);

    let rev_url = format!("{endpoint}/api/models/{repo_id}/revision/main");
    let rev_json = tokio::select! {
        biased;
        () = wait_cancelled(&mut cancel) => return abort(),
        res = get_json(&rev_url, metadata_retry) => res?,
    };
    let revision = rev_json
        .0["sha"]
        .as_str()
        .filter(|sha| !sha.is_empty() && sha.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| LocalEngineError::Unavailable("the repository has no revision".into()))?
        .to_string();
    let listing = list_files(endpoint, repo_id, &revision, metadata_retry);
    let files = tokio::select! {
        biased;
        () = wait_cancelled(&mut cancel) => return abort(),
        res = within(LISTING_TIMEOUT, listing) => res?,
    };

    if stopped(&cancel) {
        return abort();
    }
    prepare_staging(&staging, &destination, &revision)?;

    let total: u64 = files.iter().map(|f| f.size).sum();
    let present =
        |f: &RepoFile| std::fs::metadata(staging.join(&f.path)).is_ok_and(|m| m.len() == f.size);
    let missing: u64 = files.iter().filter(|f| !present(f)).map(|f| f.size).sum();
    if free_disk_bytes(&staging) < missing.saturating_add(200_000_000) {
        return Err(LocalEngineError::Unavailable(format!(
            "not enough free disk space: {repo_id} needs about {:.1} GB",
            missing as f64 / 1e9
        )));
    }

    let report = Arc::new(byte_progress(
        progress.clone(),
        "downloading",
        format!("Downloading {repo_id}"),
        total,
    ));
    let mut completed = 0u64;
    for file in &files {
        if stopped(&cancel) {
            return abort();
        }
        if !present(file) {
            let target = staging.join(&file.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(LocalEngineError::io("create model folder"))?;
            }
            let url = format!(
                "{endpoint}/{repo_id}/resolve/{revision}/{}",
                encode_path(&file.path)
            );
            let report = report.clone();
            let before = completed;
            let on_bytes = move |done| report(before + done);
            tokio::select! {
                biased;
                () = wait_cancelled(&mut cancel) => return abort(),
                res = http::download_with_retry_policy(
                    &url,
                    &target,
                    Some(file.size),
                    file.sha256.as_deref(),
                    false,
                    &on_bytes,
                    file_retry,
                ) => res?,
            }
        }
        completed += file.size;
        report(completed);
    }

    if stopped(&cancel) {
        return abort();
    }
    validate_model_dir(&staging)?;
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(LocalEngineError::io("create model folder"))?;
    }
    // A server download given up on can leave an unfinished folder in the way.
    if destination.exists() && (download_in_progress(&destination) || validate_model_dir(&destination).is_err()) {
        std::fs::remove_dir_all(&destination).map_err(LocalEngineError::io("clear unfinished model"))?;
    }
    std::fs::remove_file(staging.join(".revision")).map_err(LocalEngineError::io("finish download"))?;
    // Checking and clearing above take a while on a large model.
    if stopped(&cancel) {
        return abort();
    }
    std::fs::rename(&staging, &destination).map_err(LocalEngineError::io("finish download"))
}

/// Remove a cancelled download. A link is never followed: what it leads to is not ours.
fn discard_staging(staging: &Path) -> bool {
    let real_dir = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    if staging.parent().is_some_and(real_dir) && real_dir(staging) {
        match std::fs::remove_dir_all(staging) {
            Ok(()) => return true,
            Err(error) => tracing::warn!(%error, "could not remove the cancelled download"),
        }
    }
    false
}

/// Remove paused partial staging folder(s) under `models_dir/.downloads` matching `target`
/// (or all inactive staging folders when `target` is `None`), skipping anything in `active`.
pub(crate) fn discard_paused_staging(
    models_dir: &Path,
    target: Option<&str>,
    active: &[String],
) -> bool {
    let downloads = models_dir.join(".downloads");
    if !std::fs::symlink_metadata(&downloads).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(&downloads) else {
        return false;
    };
    let matches_entry = |entry_name: &str, repo: &str| -> bool {
        if let Ok((owner, name)) = split_repo_id(repo) {
            if entry_name.eq_ignore_ascii_case(&format!("{owner}--{name}")) {
                return true;
            }
        }
        entry_name
            .split_once("--")
            .is_some_and(|(owner, name)| crate::cleanup::model_ids_match(&format!("{owner}/{name}"), repo))
    };
    let mut removed = false;
    for entry in entries.flatten() {
        let Some(entry_name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if active.iter().any(|repo| matches_entry(&entry_name, repo)) {
            continue;
        }
        if target.is_none_or(|wanted| matches_entry(&entry_name, wanted))
            && discard_staging(&entry.path())
        {
            removed = true;
        }
    }
    if removed {
        let _ = std::fs::remove_dir(&downloads);
    }
    removed
}

/// A server using `huggingface_hub` marks files it has not finished writing.
pub(crate) fn download_in_progress(model_dir: &Path) -> bool {
    std::fs::read_dir(model_dir.join(".cache/huggingface/download"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".incomplete"))
}

/// Reuse earlier work only if it belongs to the same revision.
fn prepare_staging(staging: &Path, destination: &Path, revision: &str) -> Result<()> {
    let marker = staging.join(".revision");
    if staging.exists() && std::fs::read_to_string(&marker).ok().as_deref() != Some(revision) {
        std::fs::remove_dir_all(staging).map_err(LocalEngineError::io("discard stale download"))?;
    }
    if let Some(parent) = staging.parent() {
        std::fs::create_dir_all(parent).map_err(LocalEngineError::io("create download folder"))?;
    }
    // An interrupted server-side download leaves an incomplete model folder
    // behind. Its finished files are kept.
    if !staging.exists() && destination.exists() {
        std::fs::rename(destination, staging).map_err(LocalEngineError::io("resume download"))?;
    }
    std::fs::create_dir_all(staging).map_err(LocalEngineError::io("create download folder"))?;
    std::fs::write(&marker, revision).map_err(LocalEngineError::io("record download revision"))
}

/// GET a Hugging Face JSON document, retrying a transient hiccup per `policy`.
async fn get_json(url: &str, policy: &RetryPolicy) -> Result<(serde_json::Value, http::Headers)> {
    http::with_retry(policy, "Hugging Face metadata", || get_json_once(url)).await
}

async fn get_json_once(url: &str) -> std::result::Result<(serde_json::Value, http::Headers), Failure> {
    let response = http::send(http::Request::get(url)).await?;
    match response.status.as_u16() {
        200 => {
            let headers = response.headers.clone();
            Ok((response.json().await?, headers))
        }
        401 | 403 => Err(Failure::permanent(LocalEngineError::NotFound(
            "that Hugging Face repository does not exist or needs access".into(),
        ))),
        404 => Err(Failure::permanent(LocalEngineError::NotFound(
            "that Hugging Face repository does not exist".into(),
        ))),
        status => Err(Failure::status(
            response.status,
            &response.headers,
            LocalEngineError::Unavailable(format!("Hugging Face answered HTTP {status}")),
        )),
    }
}

async fn within<T>(limit: Duration, listing: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(limit, listing)
        .await
        .map_err(|_| LocalEngineError::Unavailable("Hugging Face took too long to list the files".into()))?
}

async fn list_files(
    endpoint: &str,
    repo_id: &str,
    revision: &str,
    policy: &RetryPolicy,
) -> Result<Vec<RepoFile>> {
    let mut next = Some(format!(
        "{endpoint}/api/models/{repo_id}/tree/{revision}?recursive=true"
    ));
    let mut files = Vec::new();
    for _page in 0..50 {
        let Some(url) = next.take() else { break };
        let (listing, headers) = get_json(&url, policy).await?;
        for entry in listing.as_array().into_iter().flatten() {
            if entry["type"] != "file" {
                continue;
            }
            let Some(path) = entry["path"].as_str() else {
                continue;
            };
            if path
                .split('/')
                .any(|part| part.starts_with('.') && part != "..")
            {
                continue;
            }
            if !Path::new(path)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            {
                return Err(LocalEngineError::Integrity(format!("unsafe file path {path}")));
            }
            let size = entry["lfs"]["size"].as_u64().or(entry["size"].as_u64());
            files.push(RepoFile {
                path: path.to_string(),
                size: size.ok_or_else(|| {
                    LocalEngineError::Unavailable(format!("no size published for {path}"))
                })?,
                sha256: entry["lfs"]["oid"].as_str().map(str::to_string),
            });
        }
        // `Link: <url>; rel="next"` pages long listings. Stay on the endpoint.
        next = headers
            .get("link")
            .and_then(|v| v.to_str().ok())
            .filter(|v| v.contains("rel=\"next\""))
            .and_then(|v| v.split_once('<')?.1.split_once('>'))
            .map(|(url, _)| url.to_string())
            .filter(|url| url.starts_with(endpoint));
    }
    if !files.iter().any(|f| f.path.ends_with(".safetensors")) {
        return Err(LocalEngineError::InvalidInput(format!(
            "{repo_id} has no safetensors weights, so this engine cannot run it"
        )));
    }
    // Skip duplicate weights in formats the engine never reads.
    files.retain(|f| {
        let extension = PathBuf::from(&f.path);
        !matches!(
            extension.extension().and_then(|e| e.to_str()),
            Some("bin" | "pt" | "pth" | "gguf" | "onnx")
        )
    });
    Ok(files)
}

fn encode_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub(crate) enum AdminOutcome {
    Done,
    /// This server cannot take or finish the download; the caller may fetch directly.
    Unsupported(String),
}

/// Ask the server to download, then follow its task until it finishes. A task that reports no
/// new bytes for `stall`, or vanishes, is cancelled and handed back to the caller.
pub(crate) async fn through_server(
    server: &Server,
    repo_id: &str,
    progress: &ProgressSink,
    poll: Duration,
    stall: Duration,
    mut cancel_rx: watch::Receiver<Stop>,
) -> Result<AdminOutcome> {
    split_repo_id(repo_id)?;
    if stopped(&cancel_rx) {
        return Err(stop_error(&cancel_rx));
    }
    let body = serde_json::json!({ "repo_id": repo_id });
    let started = tokio::select! {
        biased;
        () = wait_cancelled(&mut cancel_rx) => {
            // The server may have taken the request already.
            cancel(server, None, repo_id).await;
            return Err(stop_error(&cancel_rx));
        }
        res = server.call(Method::POST, "/admin/api/hf/download", Some(body)) => res,
    };
    let task_id = match started {
        Err(error) => return Ok(AdminOutcome::Unsupported(error.to_string())),
        Ok((200, value)) => value["task"]["task_id"].as_str().map(str::to_string),
        // Already queued: follow the existing task by repository id.
        Ok((400, value)) if value.to_string().contains("already in progress") => None,
        Ok((status @ (401 | 403 | 404 | 405 | 501 | 503), _)) => {
            return Ok(AdminOutcome::Unsupported(format!("HTTP {status}")))
        }
        Ok((status, value)) => {
            return Err(LocalEngineError::Unavailable(format!(
                "the server refused the download (HTTP {status}): {}",
                value["detail"].as_str().unwrap_or("no detail")
            )))
        }
    };

    let mut failures = 0;
    let mut last_percent = -1.0;
    let mut most_bytes = 0;
    let mut task_id = task_id;
    let mut deadline = Instant::now() + stall;
    loop {
        tokio::select! {
            biased;
            () = wait_cancelled(&mut cancel_rx) => {
                cancel(server, task_id.as_deref(), repo_id).await;
                return Err(stop_error(&cancel_rx));
            }
            () = tokio::time::sleep(poll) => {}
        }
        if Instant::now() >= deadline {
            cancel(server, task_id.as_deref(), repo_id).await;
            return Ok(AdminOutcome::Unsupported("the download stalled".into()));
        }
        let listing = tokio::select! {
            biased;
            () = wait_cancelled(&mut cancel_rx) => {
                cancel(server, task_id.as_deref(), repo_id).await;
                return Err(stop_error(&cancel_rx));
            }
            res = server.call(Method::GET, "/admin/api/hf/tasks", None) => res,
        };
        let task = match &listing {
            Ok((200, value)) => value["tasks"].as_array().and_then(|tasks| {
                tasks.iter().rev().find(|t| match &task_id {
                    Some(id) => t["task_id"] == id.as_str(),
                    None => t["repo_id"] == repo_id,
                })
            }),
            _ => None,
        };
        let Some(task) = task else {
            failures += 1;
            if failures >= 5 {
                cancel(server, task_id.as_deref(), repo_id).await;
                return Ok(AdminOutcome::Unsupported("lost track of the download".into()));
            }
            continue;
        };
        failures = 0;
        // A task found by repository is cancelled by its id.
        if task_id.is_none() {
            task_id = task["task_id"].as_str().map(str::to_string);
        }
        match task["status"].as_str() {
            Some("completed") => return Ok(AdminOutcome::Done),
            Some("cancelled") => {
                return Err(LocalEngineError::Cancelled("Download cancelled".into()))
            }
            Some("failed") => {
                return Err(LocalEngineError::Unavailable(format!(
                    "download failed: {}",
                    task["error"].as_str().unwrap_or("")
                )))
            }
            _ => {
                let done = task["downloaded_size"].as_u64().unwrap_or(0);
                let total = task["total_size"].as_u64().unwrap_or(0);
                let percent = task["progress"].as_f64().unwrap_or(0.0).floor();
                if done > most_bytes || percent > last_percent {
                    most_bytes = most_bytes.max(done);
                    deadline = Instant::now() + stall;
                }
                if percent != last_percent {
                    last_percent = percent;
                    emit(
                        progress,
                        "downloading",
                        format!("Downloading {repo_id}"),
                        Some((done, total)),
                    );
                }
            }
        }
    }
}

/// Best effort: stop the server writing into a folder that is about to be resumed directly or
/// was given up on. A task whose id is not known yet is looked up by its repository.
async fn cancel(server: &Server, task_id: Option<&str>, repo_id: &str) {
    let task_id = match task_id {
        Some(id) => Some(id.to_string()),
        None => running_task(server, repo_id).await,
    };
    let Some(id) = task_id.filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) else {
        return;
    };
    let path = format!("/admin/api/hf/cancel/{id}");
    if let Err(error) = server.call(Method::POST, &path, None).await {
        tracing::warn!(%error, "the server did not cancel the download");
    }
}

/// The id of the server's unfinished download of `repo_id`.
async fn running_task(server: &Server, repo_id: &str) -> Option<String> {
    let (_, listing) = server.call(Method::GET, "/admin/api/hf/tasks", None).await.ok()?;
    let task = listing["tasks"].as_array()?.iter().rev().find(|t| {
        t["repo_id"] == repo_id
            && !matches!(t["status"].as_str(), Some("completed" | "failed" | "cancelled"))
    })?;
    task["task_id"].as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn a_listing_that_never_answers_is_abandoned() {
        // Accepts into the backlog and never replies.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let listing = list_files(&endpoint, "org/model", "abc", &RetryPolicy::METADATA);
        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            within(Duration::from_millis(200), listing),
        )
        .await
        .expect("the listing is bounded");
        assert!(matches!(outcome, Err(LocalEngineError::Unavailable(_))));
    }

    #[test]
    fn a_cancelled_download_is_not_cleared_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(outside.join("org--model")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.path().join(".downloads")).unwrap();
        discard_staging(&dir.path().join(".downloads/org--model"));
        assert!(outside.join("org--model").is_dir());
        discard_staging(&outside.join("org--model"));
        assert!(!outside.join("org--model").exists());
    }

    #[tokio::test]
    async fn a_stalled_download_stops_at_once_and_only_a_pause_keeps_what_arrived() {
        for how in [Stop::Cancel, Stop::Pause] {
            stop_a_stalled_download(how).await;
        }
    }

    async fn stop_a_stalled_download(how: Stop) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (stalled_tx, stalled_rx) = tokio::sync::oneshot::channel::<()>();
        let stalled_tx = Arc::new(std::sync::Mutex::new(Some(stalled_tx)));

        // Serve revision & tree listing cleanly, then stall mid-body on the weights file.
        let server_task = tokio::spawn(async move {
            let mut held_streams = Vec::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let path = head.split_whitespace().nth(1).unwrap_or("");
                if path == "/api/models/org/stalled-model/revision/main" {
                    let body = r#"{"sha":"deadbeef"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                } else if path == "/api/models/org/stalled-model/tree/deadbeef?recursive=true" {
                    let body = r#"[{"type":"file","path":"config.json","size":16},{"type":"file","path":"model.safetensors","size":1048576}]"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                } else if path.ends_with("/config.json") {
                    let body = r#"{"model":"test"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                } else {
                    // Send headers + partial chunk, then stall indefinitely.
                    let resp = "HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\npartial-bytes";
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                    if let Some(tx) = stalled_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    held_streams.push(stream);
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let staging = models_dir.join(".downloads/org--stalled-model");
        let (cancel_tx, cancel_rx) = watch::channel(Stop::No);
        let progress: ProgressSink = Arc::new(|_| {});

        let download_fut = direct(
            &endpoint,
            "org/stalled-model",
            &models_dir,
            &progress,
            &RetryPolicy::DOWNLOAD,
            &RetryPolicy::METADATA,
            cancel_rx,
        );
        tokio::pin!(download_fut);

        // Wait until the weights request has stalled (staging dir now has config.json & .part).
        let started = tokio::select! {
            _ = stalled_rx => true,
            res = &mut download_fut => panic!("download finished unexpectedly: {res:?}"),
        };
        assert!(started);
        assert!(staging.exists(), "staging directory should exist before cancel");

        let t0 = Instant::now();
        cancel_tx.send(how).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(1), download_fut)
            .await
            .expect("cancel must abort within 1s");

        assert!(t0.elapsed() < Duration::from_secs(1));
        match how {
            Stop::Pause => assert!(matches!(outcome, Err(LocalEngineError::Paused(_))), "{outcome:?}"),
            _ => assert!(matches!(outcome, Err(LocalEngineError::Cancelled(_))), "{outcome:?}"),
        }
        assert_eq!(staging.join("config.json").exists(), how == Stop::Pause);
        server_task.abort();
    }
}
