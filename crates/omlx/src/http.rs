//! Small HTTP/1.1 client on hyper + rustls (ring). One process-wide connection pool, so
//! repeat requests to a host skip the TCP and TLS handshakes.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use http::{header, Method, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::rustls::crypto::hash::{Context as HashContext, Hash};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore, SupportedCipherSuite};
use tokio_rustls::TlsConnector;

use crate::error::{OmlxError, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 10;
const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const USER_AGENT: &str = "didactum";

/// Tries [`download`] makes before a transient failure is surfaced.
pub(crate) const DOWNLOAD_MAX_ATTEMPTS: u32 = 4;

/// How a transfer recovers from a transient failure: a dropped, stalled or cut-short
/// connection, a timeout, or HTTP 408, 429, 500, 502, 503 or 504. Anything else (401, 403,
/// 404, a refused redirect, a local disk error) fails at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Tries in total, the first included.
    pub max_attempts: u32,
    /// Wait before the second try; each later wait is `growth` times the one before.
    pub first_backoff: Duration,
    pub growth: u32,
    /// A `Retry-After` on HTTP 429 or 503 replaces the backoff, up to this ceiling.
    pub max_retry_after: Duration,
    /// Clean re-fetches from byte 0 after a size or SHA-256 mismatch.
    pub integrity_refetches: u32,
}

impl RetryPolicy {
    /// Model and installer downloads: 4 tries, 1 s, 2 s, 4 s apart, and one clean re-fetch.
    pub const DOWNLOAD: Self = Self {
        max_attempts: DOWNLOAD_MAX_ATTEMPTS,
        first_backoff: Duration::from_secs(1),
        growth: 2,
        max_retry_after: Duration::from_secs(30),
        integrity_refetches: 1,
    };

    /// Hugging Face metadata: 3 tries, 500 ms then 1500 ms apart.
    pub const METADATA: Self = Self {
        max_attempts: 3,
        first_backoff: Duration::from_millis(500),
        growth: 3,
        max_retry_after: Duration::from_secs(30),
        integrity_refetches: 0,
    };

    /// The wait before retry number `retry` (1 for the second try).
    fn delay(&self, retry: u32, retry_after: Option<Duration>) -> Duration {
        retry_after.map_or_else(
            || {
                self.first_backoff
                    .saturating_mul(self.growth.saturating_pow(retry.saturating_sub(1)))
            },
            |wait| wait.min(self.max_retry_after),
        )
    }
}

/// A failed try, and whether another could succeed.
#[derive(Debug)]
pub(crate) struct Failure {
    pub error: OmlxError,
    transient: bool,
    retry_after: Option<Duration>,
}

impl Failure {
    pub fn permanent(error: OmlxError) -> Self {
        Self {
            error,
            transient: false,
            retry_after: None,
        }
    }

    /// An error status: transient for 408, 429 and 5xx gateway trouble, with the
    /// server's `Retry-After` honoured on 429 and 503.
    pub fn status(status: StatusCode, headers: &Headers, error: OmlxError) -> Self {
        let code = status.as_u16();
        Self {
            error,
            transient: matches!(code, 408 | 429 | 500 | 502 | 503 | 504),
            retry_after: matches!(code, 429 | 503)
                .then(|| retry_after(headers))
                .flatten(),
        }
    }
}

impl From<OmlxError> for Failure {
    /// The network said no (reset, timeout, stall, cut short): try again. A refusal this
    /// client made on purpose, a bad URL or a local IO error will not change: stop.
    fn from(error: OmlxError) -> Self {
        let transient = match &error {
            OmlxError::Unavailable(why) => ![
                "refusing",
                "too many redirects",
                "redirect without a location",
                "response too large",
                "invalid JSON response",
            ]
            .iter()
            .any(|permanent| why.starts_with(permanent)),
            _ => false,
        };
        Self {
            error,
            transient,
            retry_after: None,
        }
    }
}

/// Run `attempt` until it succeeds, retrying transient failures (and integrity failures,
/// from scratch) as `policy` allows. `what` names the transfer in the log, never a path.
pub(crate) async fn with_retry<T, F, Fut>(policy: &RetryPolicy, what: &str, mut attempt: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = std::result::Result<T, Failure>>,
{
    let mut tries = 1;
    let mut refetches = 0;
    loop {
        let failure = match attempt().await {
            Ok(value) => return Ok(value),
            Err(failure) => failure,
        };
        let delay = if failure.transient && tries < policy.max_attempts {
            tries += 1;
            policy.delay(tries - 1, failure.retry_after)
        } else if matches!(failure.error, OmlxError::Integrity(_))
            && refetches < policy.integrity_refetches
        {
            // The corrupt partial file is already gone: start again from byte 0.
            refetches += 1;
            Duration::ZERO
        } else {
            return Err(failure.error);
        };
        tracing::warn!(
            what,
            tries,
            refetches,
            delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            error = %failure.error,
            "transfer failed; retrying"
        );
        tokio::time::sleep(delay).await;
    }
}

pub(crate) struct Request<'a> {
    pub method: Method,
    pub url: &'a str,
    pub bearer: Option<&'a str>,
    pub json: Option<serde_json::Value>,
    pub range_from: Option<u64>,
    /// How long to wait for the response headers.
    pub timeout: Duration,
    /// Permit plain `http://` to hosts other than loopback (a user's own oMLX).
    pub allow_remote_http: bool,
}

impl<'a> Request<'a> {
    pub fn get(url: &'a str) -> Self {
        Self {
            method: Method::GET,
            url,
            bearer: None,
            json: None,
            range_from: None,
            timeout: IDLE_TIMEOUT,
            allow_remote_http: false,
        }
    }
}

pub(crate) type Headers = http::HeaderMap;

/// An oMLX server and the key it expects.
#[derive(Clone)]
pub(crate) struct Server {
    /// Scheme and authority, without `/v1`.
    pub base_url: String,
    pub api_key: Option<String>,
}

impl Server {
    /// Status and JSON body (`null` when the body is not JSON).
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        json: Option<serde_json::Value>,
    ) -> Result<(u16, serde_json::Value)> {
        self.call_within(method, path, json, Duration::from_secs(10))
            .await
    }

    pub async fn call_within(
        &self,
        method: Method,
        path: &str,
        json: Option<serde_json::Value>,
        limit: Duration,
    ) -> Result<(u16, serde_json::Value)> {
        let url = format!("{}{path}", self.base_url);
        let mut request = Request::get(&url);
        request.method = method;
        request.bearer = self.api_key.as_deref();
        request.json = json;
        request.timeout = limit;
        request.allow_remote_http = true;
        timeout(limit, async {
            let response = send(request).await?;
            let status = response.status.as_u16();
            let body = response.json().await.unwrap_or(serde_json::Value::Null);
            Ok((status, body))
        })
        .await
        .map_err(|_| OmlxError::Unavailable(format!("{} timed out", self.base_url)))?
    }
}

/// What a fire-and-forget JSON POST got back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PostOutcome {
    pub status: u16,
    /// `Retry-After` in seconds, when the server sent one.
    pub retry_after: Option<Duration>,
}

/// POST a JSON body and report the status, discarding the response body. Plain `http://`
/// is refused except to loopback, so diagnostics only ever leave the Mac encrypted.
pub async fn post_json(url: &str, body: serde_json::Value, limit: Duration) -> Result<PostOutcome> {
    let mut request = Request::get(url);
    request.method = Method::POST;
    request.json = Some(body);
    request.timeout = limit;
    let response = send(request).await?;
    Ok(PostOutcome {
        status: response.status.as_u16(),
        retry_after: retry_after(&response.headers),
    })
}

/// `Retry-After` as delta-seconds. The HTTP-date form is ignored: callers back off anyway.
fn retry_after(headers: &Headers) -> Option<Duration> {
    let raw = headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim();
    raw.parse::<u64>().ok().map(Duration::from_secs)
}

pub(crate) struct Response {
    pub status: StatusCode,
    pub headers: Headers,
    body: Incoming,
}

impl Response {
    /// Next body chunk, or `None` at the end.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>> {
        loop {
            let frame = timeout(IDLE_TIMEOUT, self.body.frame())
                .await
                .map_err(|_| OmlxError::Unavailable("the connection stalled".into()))?;
            match frame {
                None => return Ok(None),
                Some(Err(e)) => {
                    return Err(OmlxError::Unavailable(format!("connection lost: {e}")))
                }
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Ok(Some(data));
                    }
                }
            }
        }
    }

    pub async fn json(mut self) -> Result<serde_json::Value> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_JSON_BYTES {
                return Err(OmlxError::Unavailable("response too large".into()));
            }
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| OmlxError::Unavailable(format!("invalid JSON response: {e}")))
    }
}

struct Target {
    secure: bool,
    host: String,
    port: u16,
    authority: String,
    path_and_query: String,
}

fn parse(url: &str) -> Result<Target> {
    let bad = || OmlxError::InvalidInput(format!("unsupported URL: {url}"));
    let uri: Uri = url.parse().map_err(|_| bad())?;
    let secure = match uri.scheme_str() {
        Some("https") => true,
        Some("http") => false,
        _ => return Err(bad()),
    };
    let authority = uri.authority().ok_or_else(bad)?;
    if authority.as_str().contains('@') {
        return Err(bad());
    }
    Ok(Target {
        secure,
        host: authority.host().trim_matches(['[', ']']).to_string(),
        port: authority
            .port_u16()
            .unwrap_or(if secure { 443 } else { 80 }),
        authority: authority.as_str().to_string(),
        path_and_query: uri
            .path_and_query()
            .map_or_else(|| "/".to_string(), |p| p.as_str().to_string()),
    })
}

/// `url` names a loopback host (and parses).
pub(crate) fn is_loopback_url(url: &str) -> bool {
    parse(url).is_ok_and(|target| is_loopback(&target.host))
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Resolve a `Location` header against the URL that returned it.
fn join(base: &str, location: &str) -> Result<String> {
    if location.starts_with("http://") || location.starts_with("https://") {
        return Ok(location.to_string());
    }
    let base = parse(base)?;
    let scheme = if base.secure { "https" } else { "http" };
    if let Some(rest) = location.strip_prefix("//") {
        return Ok(format!("{scheme}://{rest}"));
    }
    let path = if location.starts_with('/') {
        location.to_string()
    } else {
        let path = base.path_and_query.split('?').next().unwrap_or("/");
        let directory = path.rsplit_once('/').map_or("", |(d, _)| d);
        format!("{directory}/{location}")
    };
    Ok(format!("{scheme}://{}{path}", base.authority))
}

/// Send a request. GETs follow redirects; credentials are never forwarded to a
/// different host, and HTTPS never downgrades to HTTP.
pub(crate) async fn send(request: Request<'_>) -> Result<Response> {
    let mut url = request.url.to_string();
    let mut bearer = request.bearer;
    for _ in 0..=MAX_REDIRECTS {
        let target = parse(&url)?;
        if !target.secure && !request.allow_remote_http && !is_loopback(&target.host) {
            return Err(OmlxError::InvalidInput(format!(
                "refusing an unencrypted download from {}",
                target.host
            )));
        }
        let response = timeout(request.timeout, send_once(&request, &target, bearer))
            .await
            .map_err(|_| OmlxError::Unavailable(format!("{} timed out", target.authority)))??;

        if response.status.is_redirection() && request.method == Method::GET {
            let location = response
                .headers
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| OmlxError::Unavailable("redirect without a location".into()))?;
            let next = join(&url, location)?;
            let next_target = parse(&next)?;
            if target.secure && !next_target.secure {
                return Err(OmlxError::Unavailable(
                    "refusing a redirect from HTTPS to HTTP".into(),
                ));
            }
            if next_target.authority != target.authority {
                bearer = None;
            }
            url = next;
            continue;
        }
        return Ok(response);
    }
    Err(OmlxError::Unavailable("too many redirects".into()))
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

impl Connection for Box<dyn Io> {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

type ConnectError = Box<dyn std::error::Error + Send + Sync>;

/// Dials plain TCP or TLS for the pool. The URL is already parsed and vetted by [`send`].
#[derive(Clone)]
struct Connector;

impl tower_service::Service<Uri> for Connector {
    type Response = TokioIo<Box<dyn Io>>;
    type Error = ConnectError;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Response, ConnectError>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<std::result::Result<(), ConnectError>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        Box::pin(async move {
            let target = parse(&uri.to_string())?;
            let tcp = timeout(
                CONNECT_TIMEOUT,
                TcpStream::connect((target.host.as_str(), target.port)),
            )
            .await??;
            let stream: Box<dyn Io> = if target.secure {
                let name = ServerName::try_from(target.host.clone())?;
                Box::new(tls_connector()?.connect(name, tcp).await?)
            } else {
                Box::new(tcp)
            };
            Ok(TokioIo::new(stream))
        })
    }
}

fn client() -> &'static Client<Connector, Full<Bytes>> {
    static CLIENT: OnceLock<Client<Connector, Full<Bytes>>> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .build(Connector)
    })
}

/// Root certificates are loaded once per process.
fn tls_connector() -> Result<TlsConnector> {
    static TLS: OnceLock<TlsConnector> = OnceLock::new();
    if let Some(connector) = TLS.get() {
        return Ok(connector.clone());
    }
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| OmlxError::Internal(format!("TLS setup: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(TLS
        .get_or_init(|| TlsConnector::from(Arc::new(config)))
        .clone())
}

async fn send_once(
    request: &Request<'_>,
    target: &Target,
    bearer: Option<&str>,
) -> Result<Response> {
    let scheme = if target.secure { "https" } else { "http" };
    let mut builder = http::Request::builder()
        .method(request.method.clone())
        .uri(format!(
            "{scheme}://{}{}",
            target.authority, target.path_and_query
        ))
        .header(header::HOST, &target.authority)
        .header(header::USER_AGENT, USER_AGENT)
        .header(header::ACCEPT, "application/json, */*");
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(from) = request.range_from {
        builder = builder.header(header::RANGE, format!("bytes={from}-"));
    }
    let body = match &request.json {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Bytes::from(value.to_string())
        }
        None => Bytes::new(),
    };
    let message = builder
        .body(Full::new(body))
        .map_err(|e| OmlxError::InvalidInput(format!("bad request: {e}")))?;

    let (parts, body) = client()
        .request(message)
        .await
        .map_err(|e| {
            let mut cause: &dyn std::error::Error = &e;
            while let Some(source) = cause.source() {
                cause = source;
            }
            OmlxError::Unavailable(if e.is_connect() {
                format!("cannot reach {}: {cause}", target.authority)
            } else {
                format!("request to {} failed: {cause}", target.authority)
            })
        })?
        .into_parts();
    Ok(Response {
        status: parts.status,
        headers: parts.headers,
        body,
    })
}

/// Streaming SHA-256 using the hash that ships with the TLS provider.
pub(crate) struct Sha256(Box<dyn HashContext>);

impl Sha256 {
    pub fn new() -> Result<Self> {
        match rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256 {
            SupportedCipherSuite::Tls13(suite) => {
                let hash: &dyn Hash = suite.common.hash_provider;
                Ok(Self(hash.start()))
            }
            _ => Err(OmlxError::Internal("SHA-256 is unavailable".into())),
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    pub fn finish(self) -> String {
        hex::encode(self.0.finish().as_ref())
    }
}

/// Download `url` to `destination`, resuming from `destination.part` and checking
/// size and digest before the final name appears. `progress` receives the bytes
/// present so far. Transient failures are retried per [`RetryPolicy::DOWNLOAD`], each
/// retry resuming the `.part` file with `Range`.
pub(crate) async fn download(
    url: &str,
    destination: &Path,
    size: Option<u64>,
    sha256: Option<&str>,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> Result<()> {
    download_with(url, destination, size, sha256, false, progress).await
}

/// `download`, optionally permitting plain `http://` to a LAN host the user named.
pub(crate) async fn download_with(
    url: &str,
    destination: &Path,
    size: Option<u64>,
    sha256: Option<&str>,
    allow_remote_http: bool,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> Result<()> {
    download_with_retry_policy(
        url,
        destination,
        size,
        sha256,
        allow_remote_http,
        progress,
        &RetryPolicy::DOWNLOAD,
    )
    .await
}

/// `download_with` under an explicit retry policy.
pub(crate) async fn download_with_retry_policy(
    url: &str,
    destination: &Path,
    size: Option<u64>,
    sha256: Option<&str>,
    allow_remote_http: bool,
    progress: &(dyn Fn(u64) + Send + Sync),
    policy: &RetryPolicy,
) -> Result<()> {
    let what = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    with_retry(policy, &what, || {
        download_once(url, destination, size, sha256, allow_remote_http, progress)
    })
    .await
}

fn hash_partial(part: &Path, mut hasher: Sha256) -> Result<(Sha256, u64)> {
    use std::io::Read;
    let mut file = std::fs::File::open(part).map_err(OmlxError::io("open partial download"))?;
    let mut buffer = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(OmlxError::io("read partial download"))?;
        if read == 0 {
            return Ok((hasher, done));
        }
        hasher.update(&buffer[..read]);
        done += read as u64;
    }
}

/// One try: resume the `.part` file, then verify it whole.
async fn download_once(
    url: &str,
    destination: &Path,
    size: Option<u64>,
    sha256: Option<&str>,
    allow_remote_http: bool,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> std::result::Result<(), Failure> {
    let mut part = destination.as_os_str().to_owned();
    part.push(".part");
    let part = std::path::PathBuf::from(part);
    let mut hasher = Sha256::new()?;
    let mut done = 0u64;

    // Re-hash what an earlier attempt left, so a resumed file is verified whole.
    // Gigabytes of hashing stay off the async workers.
    let existing = tokio::fs::metadata(&part).await.map(|m| m.len()).ok();
    if existing.is_some_and(|len| size.is_some_and(|total| len <= total)) {
        let path = part.clone();
        (hasher, done) = tokio::task::spawn_blocking(move || hash_partial(&path, hasher))
            .await
            .map_err(|e| OmlxError::Internal(format!("hash partial download: {e}")))??;
    }

    if size != Some(done) || done == 0 {
        let mut request = Request::get(url);
        request.range_from = (done > 0).then_some(done);
        request.allow_remote_http = allow_remote_http;
        let mut response = send(request).await?;
        if done > 0 && response.status == StatusCode::OK {
            // The server ignored the range: start over.
            hasher = Sha256::new()?;
            done = 0;
        } else if !response.status.is_success() {
            let code = response.status.as_u16();
            return Err(Failure::status(
                response.status,
                &response.headers,
                OmlxError::Unavailable(format!("download failed with HTTP {code}")),
            ));
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(done > 0)
            .truncate(done == 0)
            .open(&part)
            .await
            .map_err(OmlxError::io("create download file"))?;
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(error) => {
                    // Land what arrived before the next try measures the file to resume it.
                    let _ = file.flush().await;
                    return Err(error.into());
                }
            };
            file.write_all(&chunk)
                .await
                .map_err(OmlxError::io("write download"))?;
            hasher.update(&chunk);
            done += chunk.len() as u64;
            progress(done);
        }
        file.flush()
            .await
            .map_err(OmlxError::io("write download"))?;
    }

    let size_ok = size.is_none_or(|total| total == done);
    if !size_ok && size.is_some_and(|total| done < total) {
        // Keep the partial file: the next attempt resumes it.
        return Err(OmlxError::Unavailable("download was cut short".into()).into());
    }
    let digest_ok = sha256.is_none_or(|expected| expected.eq_ignore_ascii_case(&hasher.finish()));
    if !size_ok || !digest_ok {
        tokio::fs::remove_file(&part)
            .await
            .map_err(OmlxError::io("discard bad download"))?;
        return Err(OmlxError::Integrity(format!(
            "{} does not match its published {}",
            destination
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            if size_ok { "SHA-256" } else { "size" }
        ))
        .into());
    }
    tokio::fs::rename(&part, destination)
        .await
        .map_err(OmlxError::io("finish download"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn read_request_head(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn offline_plain_http_refuses_non_loopback_and_allows_loopback() {
        assert!(is_loopback_url("http://127.0.0.1:8000/health"));
        assert!(is_loopback_url("http://LOCALHOST:8000/health"));
        assert!(is_loopback_url("http://[::1]:8000/health"));
        assert!(!is_loopback_url("http://remote-host.invalid:8000/health"));

        // Refused before any TCP connect is attempted (zero phone-home).
        let err = post_json(
            "http://phone-home.invalid/v1/telemetry",
            serde_json::json!({"ok": true}),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OmlxError::InvalidInput(ref msg) if msg.contains("refusing an unencrypted download")),
            "{err:?}"
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_request_head(&mut stream).await;
            let resp = "HTTP/1.1 202 Accepted\r\nRetry-After: 7\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes()).await;
        });

        let out = post_json(
            &format!("http://{addr}/events"),
            serde_json::json!({"event": "local"}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(out.status, 202);
        assert_eq!(out.retry_after, Some(Duration::from_secs(7)));
    }

    #[tokio::test]
    async fn redirect_strips_bearer_across_authorities_and_refuses_remote_plain_http() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);
        tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut stream, _)) = target.accept().await else {
                    break;
                };
                let head = read_request_head(&mut stream).await;
                captured_srv.lock().unwrap().push(head);
                let body = r#"{"ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin.local_addr().unwrap();
        let captured_origin = Arc::clone(&captured);
        tokio::spawn(async move {
            for idx in 0..3 {
                let Ok((mut stream, _)) = origin.accept().await else {
                    break;
                };
                let head = read_request_head(&mut stream).await;
                captured_origin.lock().unwrap().push(head);
                let location = match idx {
                    0 => "/same-host".to_string(),
                    1 => format!("http://{target_addr}/cross-host"),
                    _ => "http://evil.invalid/steal".to_string(),
                };
                let resp = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        // Cross-authority redirect MUST strip Authorization: Bearer.
        let start_url = format!("http://{origin_addr}/start");
        let mut req = Request::get(&start_url);
        req.bearer = Some("secret-token");
        let resp = send(req).await.unwrap();
        assert_eq!(resp.status, StatusCode::OK);

        // Also verify loopback -> non-loopback plain HTTP redirect is refused!
        let leak_url = format!("http://{origin_addr}/leak");
        let mut leak_req = Request::get(&leak_url);
        leak_req.bearer = Some("secret-token");
        let err = send(leak_req).await.err().unwrap();
        assert!(
            matches!(err, OmlxError::InvalidInput(ref msg) if msg.contains("refusing an unencrypted download")),
            "{err:?}"
        );

        let heads = captured.lock().unwrap();
        let same_host = heads
            .iter()
            .find(|h| h.contains("/same-host"))
            .expect("same-host request recorded");
        assert!(
            same_host.to_ascii_lowercase().contains("authorization: bearer secret-token"),
            "same-host redirect should keep bearer: {same_host}"
        );
        let cross = heads
            .iter()
            .find(|h| h.contains("/cross-host"))
            .expect("cross-host request recorded");
        assert!(
            !cross.to_ascii_lowercase().contains("authorization:"),
            "bearer leaked across authorities: {cross}"
        );
    }

    #[tokio::test]
    async fn repeat_calls_to_one_server_share_a_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            // One connection only: a second dial would never be answered.
            let (mut stream, _) = listener.accept().await.unwrap();
            while !read_request_head(&mut stream).await.is_empty() {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                    .await;
            }
        });
        let server = Server {
            base_url: format!("http://{addr}"),
            api_key: None,
        };
        for _ in 0..2 {
            let (status, _) = server
                .call_within(Method::GET, "/health", None, Duration::from_secs(2))
                .await
                .unwrap();
            assert_eq!(status, 200);
        }
    }

    #[tokio::test]
    async fn call_within_times_out_when_server_stalls_on_response_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_request_head(&mut stream).await;
            // Send headers immediately, then stall mid-body past `limit`.
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\n\r\n{\"status\":")
                .await;
            let _ = hold_rx.await;
        });

        let server = Server {
            base_url: format!("http://{addr}"),
            api_key: Some("k".into()),
        };
        let err = server
            .call_within(Method::GET, "/health", None, Duration::from_millis(120))
            .await
            .unwrap_err();
        assert!(
            matches!(err, OmlxError::Unavailable(ref msg) if msg.contains("timed out")),
            "{err:?}"
        );
        let _ = hold_tx.send(());
    }

    #[tokio::test]
    async fn download_with_retry_handles_503_stall_range_resume_and_401_permanent_fail() {
        let payload = b"0123456789abcdef";
        let mut hasher = Sha256::new().unwrap();
        hasher.update(payload);
        let digest = hasher.finish();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let script = Arc::new(Mutex::new(VecDeque::from([
            "cut",
            "503",
            "full",
            "401",
        ])));
        let seen_ranges = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let script_srv = Arc::clone(&script);
        let ranges_srv = Arc::clone(&seen_ranges);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let head = read_request_head(&mut stream).await;
                let range = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|l| l.strip_prefix("range:").map(|v| v.trim().to_string()));
                ranges_srv.lock().unwrap().push(range);
                let action = script_srv.lock().unwrap().pop_front().unwrap_or("404");
                match action {
                    "cut" => {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.write_all(&payload[..6]).await;
                    }
                    "503" => {
                        let _ = stream
                            .write_all(b"HTTP/1.1 503 Busy\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                    "full" => {
                        let rest = &payload[6..];
                        let resp = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            rest.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.write_all(rest).await;
                    }
                    "401" => {
                        let _ = stream
                            .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                    _ => {}
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("weights.bin");
        let fast = RetryPolicy {
            max_attempts: 4,
            first_backoff: Duration::from_millis(5),
            growth: 1,
            max_retry_after: Duration::from_millis(20),
            integrity_refetches: 1,
        };
        let bytes_seen = Arc::new(Mutex::new(Vec::new()));
        let bytes_cb = Arc::clone(&bytes_seen);
        download_with_retry_policy(
            &format!("http://{addr}/weights.bin"),
            &dest,
            Some(payload.len() as u64),
            Some(&digest),
            false,
            &move |n| bytes_cb.lock().unwrap().push(n),
            &fast,
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        assert_eq!(
            *seen_ranges.lock().unwrap(),
            vec![None, Some("bytes=6-".into()), Some("bytes=6-".into())]
        );
        assert_eq!(bytes_seen.lock().unwrap().last().copied(), Some(payload.len() as u64));

        // 401 fails permanently on the first try without retrying.
        let dest2 = dir.path().join("auth.bin");
        let err = download_with_retry_policy(
            &format!("http://{addr}/auth.bin"),
            &dest2,
            None,
            None,
            false,
            &|_| {},
            &fast,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OmlxError::Unavailable(ref m) if m.contains("401")),
            "{err:?}"
        );
        assert_eq!(seen_ranges.lock().unwrap().len(), 4);
    }
}
