//! The one HTTPS client Didactum ships, for callers outside this crate (the app
//! updater). HTTPS always; plain `http://` only to loopback, or to a LAN host when the
//! caller says the user named it.

use std::path::Path;

use crate::error::{LocalEngineError, Result};
use crate::http::{self, Request};

/// GET `url` and parse the body as JSON. Redirects are followed; HTTPS never downgrades.
pub async fn fetch_json(url: &str, allow_lan_http: bool) -> Result<serde_json::Value> {
    fetch_json_as(url, None, allow_lan_http).await
}

/// [`fetch_json`] as the holder of `bearer`, which no redirect takes to another host.
pub async fn fetch_json_as(url: &str, bearer: Option<&str>, allow_lan_http: bool) -> Result<serde_json::Value> {
    let mut request = Request::get(url);
    request.bearer = bearer;
    request.allow_remote_http = allow_lan_http;
    let response = http::send(request).await?;
    if !response.status.is_success() {
        return Err(LocalEngineError::Unavailable(format!(
            "{url} answered HTTP {}",
            response.status.as_u16()
        )));
    }
    response.json().await
}

/// Download `url` to `destination`, resuming a `.part` file, and refuse it unless the
/// size and SHA-256 match. The final name appears only for a verified file.
pub async fn download_verified(
    url: &str,
    destination: &Path,
    size: Option<u64>,
    sha256: &str,
    allow_lan_http: bool,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> Result<()> {
    http::download_with(url, destination, size, Some(sha256), allow_lan_http, progress).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn remote_fetch_and_download_enforce_offline_http_guard_and_sha256_integrity() {
        // Non-loopback plain HTTP must fail before any connect when allow_lan_http is false.
        let err = fetch_json("http://lan-host.invalid/manifest.json", false)
            .await
            .unwrap_err();
        assert!(
            matches!(err, LocalEngineError::InvalidInput(ref msg) if msg.contains("refusing an unencrypted download")),
            "{err:?}"
        );

        let payload = br#"{"version":"0.4.6"}"#;
        let mut hasher = http::Sha256::new();
        hasher.update(payload);
        let good_sha = hasher.finish();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let bad_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bad_hits_srv = std::sync::Arc::clone(&bad_hits);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body) = match path {
                    "/ok.json" => ("200 OK", payload.as_slice()),
                    "/down.json" => ("503 Service Unavailable", b"".as_slice()),
                    "/bad.json" => {
                        bad_hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        ("200 OK", payload.as_slice())
                    }
                    _ => ("200 OK", payload.as_slice()),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(body).await;
            }
        });

        let json = fetch_json(&format!("http://{addr}/ok.json"), false)
            .await
            .unwrap();
        assert_eq!(json["version"], "0.4.6");

        let http_err = fetch_json(&format!("http://{addr}/down.json"), false)
            .await
            .unwrap_err();
        assert!(
            matches!(http_err, LocalEngineError::Unavailable(ref msg) if msg.contains("HTTP 503")),
            "{http_err:?}"
        );

        let dir = tempfile::tempdir().unwrap();
        let bad_dest = dir.path().join("bad.json");
        let integrity_err = download_verified(
            &format!("http://{addr}/bad.json"),
            &bad_dest,
            Some(payload.len() as u64),
            &"0".repeat(64),
            false,
            &|_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(integrity_err, LocalEngineError::Integrity(_)), "{integrity_err:?}");
        assert_eq!(bad_hits.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(!bad_dest.exists());

        let good_dest = dir.path().join("good.json");
        download_verified(
            &format!("http://{addr}/good.json"),
            &good_dest,
            Some(payload.len() as u64),
            &good_sha,
            false,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&good_dest).unwrap(), payload);
    }
}
