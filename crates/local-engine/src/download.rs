//! Model downloads: through a connected server's admin API, or directly from
//! Hugging Face over plain HTTPS (what `HF_HUB_DISABLE_XET=1` gives you).

use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ::http::Method;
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
) -> Result<()> {
    let (owner, name) = split_repo_id(repo_id)?;
    let endpoint = endpoint.trim_end_matches('/');
    let destination = models_dir.join(owner).join(name);
    emit(progress, "resolving", format!("Looking up {repo_id}"), None);

    let revision = get_json(&format!("{endpoint}/api/models/{repo_id}/revision/main"), metadata_retry)
        .await?
        .0["sha"]
        .as_str()
        .filter(|sha| !sha.is_empty() && sha.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| LocalEngineError::Unavailable("the repository has no revision".into()))?
        .to_string();
    let listing = list_files(endpoint, repo_id, &revision, metadata_retry);
    let files = within(LISTING_TIMEOUT, listing).await?;

    let staging = models_dir
        .join(".downloads")
        .join(format!("{owner}--{name}"));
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
            http::download_with_retry_policy(
                &url,
                &target,
                Some(file.size),
                file.sha256.as_deref(),
                false,
                &move |done| report(before + done),
                file_retry,
            )
            .await?;
        }
        completed += file.size;
        report(completed);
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
    std::fs::rename(&staging, &destination).map_err(LocalEngineError::io("finish download"))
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
            "{repo_id} has no safetensors weights, so Didactum Engine cannot run it"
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
) -> Result<AdminOutcome> {
    split_repo_id(repo_id)?;
    let body = serde_json::json!({ "repo_id": repo_id });
    let started = server
        .call(Method::POST, "/admin/api/hf/download", Some(body))
        .await;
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
        tokio::time::sleep(poll).await;
        if Instant::now() >= deadline {
            cancel(server, task_id.as_deref()).await;
            return Ok(AdminOutcome::Unsupported("the download stalled".into()));
        }
        let listing = server.call(Method::GET, "/admin/api/hf/tasks", None).await;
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
                cancel(server, task_id.as_deref()).await;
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
            Some(state @ ("failed" | "cancelled")) => {
                return Err(LocalEngineError::Unavailable(format!(
                    "download {state}: {}",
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

/// Best effort: stop the server writing into a folder that is about to be resumed directly.
async fn cancel(server: &Server, task_id: Option<&str>) {
    let Some(id) = task_id.filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) else {
        return;
    };
    let path = format!("/admin/api/hf/cancel/{id}");
    if let Err(error) = server.call(Method::POST, &path, None).await {
        tracing::warn!(%error, "the server did not cancel the download");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
