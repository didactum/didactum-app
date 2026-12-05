//! The one HTTPS client Didactum ships, for callers outside this crate (the app
//! updater). HTTPS always; plain `http://` only to loopback, or to a LAN host when the
//! caller says the user named it.

use std::path::Path;

use crate::error::{OmlxError, Result};
use crate::http::{self, Request};

/// GET `url` and parse the body as JSON. Redirects are followed; HTTPS never downgrades.
pub async fn fetch_json(url: &str, allow_lan_http: bool) -> Result<serde_json::Value> {
    let mut request = Request::get(url);
    request.allow_remote_http = allow_lan_http;
    let response = http::send(request).await?;
    if !response.status.is_success() {
        return Err(OmlxError::Unavailable(format!(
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
