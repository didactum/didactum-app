//! Small HTTP/1.1 client on hyper + rustls (ring). One process-wide connection pool, so
//! repeat requests to a host skip the TCP and TLS handshakes.

use std::fmt;
use std::future::Future;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::{header, Method, StatusCode, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{
    self, ClientConfig, DigitallySignedStruct, Error as RustlsError, RootCertStore,
    SignatureScheme,
};
use tokio_rustls::TlsConnector;

pub(crate) use protocol::sha256::Sha256;

use crate::error::{LocalEngineError, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const LAN_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 10;
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const USER_AGENT: &str = "didactum";

/// Actionable macOS Local Network privacy diagnostic when LAN dialing fails with
/// `EHOSTUNREACH` (macOS errno 65) or `PermissionDenied`.
pub const LOCAL_NETWORK_PERMISSION_MSG: &str = concat!("macOS blocked Local Network access for ", protocol::brand_display!(), ". Open System Settings → Privacy & Security → Local Network and enable ", protocol::brand_display!(), " (if already on, toggle it off and back on after updating).");

/// Tries [`download`] makes before a transient failure is surfaced.
pub(crate) const DOWNLOAD_MAX_ATTEMPTS: u32 = 4;

/// How a transfer recovers from a transient failure: a dropped, stalled or cut-short
/// connection, a timeout, or HTTP 408, 429 or 5xx. Anything else (401, 403,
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
    pub error: LocalEngineError,
    transient: bool,
    retry_after: Option<Duration>,
}

impl Failure {
    pub fn permanent(error: LocalEngineError) -> Self {
        Self {
            error,
            transient: false,
            retry_after: None,
        }
    }

    /// An error status: transient for 408, 429 and 5xx, with the
    /// server's `Retry-After` honoured on 429 and 503.
    pub fn status(status: StatusCode, headers: &Headers, error: LocalEngineError) -> Self {
        let code = status.as_u16();
        Self {
            error,
            transient: matches!(code, 408 | 429 | 500..=599),
            retry_after: matches!(code, 429 | 503)
                .then(|| retry_after(headers))
                .flatten(),
        }
    }
}

impl From<LocalEngineError> for Failure {
    /// The network said no (reset, timeout, stall, cut short): try again. A refusal this
    /// client made on purpose, a bad URL or a local IO error will not change: stop.
    fn from(error: LocalEngineError) -> Self {
        let transient = match &error {
            LocalEngineError::Unavailable(why) => ![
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
        } else if matches!(failure.error, LocalEngineError::Integrity(_))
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
    /// Permit plain `http://` to hosts other than loopback (a user's own server).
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

/// A model server and the key it expects.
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
        .map_err(|_| LocalEngineError::Unavailable(format!("{} timed out", self.base_url)))?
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

/// [`post_json`] for a caller that needs the answer: the status, and the body when it is JSON.
pub async fn post_for_json(url: &str, body: serde_json::Value, limit: Duration) -> Result<(u16, serde_json::Value)> {
    ask_for_json(Method::POST, url, body, limit).await
}

/// [`post_for_json`] with `DELETE`.
pub async fn delete_for_json(url: &str, body: serde_json::Value, limit: Duration) -> Result<(u16, serde_json::Value)> {
    ask_for_json(Method::DELETE, url, body, limit).await
}

async fn ask_for_json(
    method: Method,
    url: &str,
    body: serde_json::Value,
    limit: Duration,
) -> Result<(u16, serde_json::Value)> {
    let mut request = Request::get(url);
    request.method = method;
    request.json = Some(body);
    request.timeout = limit;
    let response = send(request).await?;
    let status = response.status.as_u16();
    Ok((status, response.json().await.unwrap_or_default()))
}

/// `Retry-After` as delta-seconds. The HTTP-date form is ignored: callers back off anyway.
fn retry_after(headers: &Headers) -> Option<Duration> {
    let raw = headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim();
    raw.parse::<u64>().ok().map(Duration::from_secs)
}

/// Error reading a bounded HTTP response body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyReadError {
    TimedOut,
    TooLarge,
    Transport(String),
}

impl fmt::Display for BodyReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimedOut => f.write_str("response body timed out"),
            Self::TooLarge => f.write_str("response body exceeded size limit"),
            Self::Transport(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for BodyReadError {}

/// Collect an HTTP/1.1 response body up to `max_bytes` within `read_timeout`.
pub async fn collect_limited_body(
    body: Incoming,
    max_bytes: usize,
    read_timeout: Duration,
) -> std::result::Result<Bytes, BodyReadError> {
    let limited = Limited::new(body, max_bytes);
    let collected = timeout(read_timeout, limited.collect())
        .await
        .map_err(|_| BodyReadError::TimedOut)?
        .map_err(|err| {
            if err.is::<LengthLimitError>() {
                BodyReadError::TooLarge
            } else {
                BodyReadError::Transport(err.to_string())
            }
        })?;
    Ok(collected.to_bytes())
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
                .map_err(|_| LocalEngineError::Unavailable("the connection stalled".into()))?;
            match frame {
                None => return Ok(None),
                Some(Err(e)) => {
                    return Err(LocalEngineError::Unavailable(format!("connection lost: {e}")))
                }
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Ok(Some(data));
                    }
                }
            }
        }
    }

    pub async fn json(self) -> Result<serde_json::Value> {
        let bytes = collect_limited_body(self.body, MAX_JSON_BYTES, IDLE_TIMEOUT)
            .await
            .map_err(|err| match err {
                BodyReadError::TimedOut => LocalEngineError::Unavailable("the connection stalled".into()),
                BodyReadError::TooLarge => LocalEngineError::Unavailable("response too large".into()),
                BodyReadError::Transport(e) => {
                    LocalEngineError::Unavailable(format!("connection lost: {e}"))
                }
            })?;
        serde_json::from_slice(&bytes)
            .map_err(|e| LocalEngineError::Unavailable(format!("invalid JSON response: {e}")))
    }
}

/// Parsed HTTP/HTTPS URL components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTarget {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub explicit_port: Option<u16>,
    pub authority: String,
    pub path_and_query: String,
}

/// Parse an `http://` or `https://` URL, rejecting embedded credentials or empty hosts.
pub fn parse_url(url: &str) -> Result<ParsedTarget> {
    let bad = || LocalEngineError::InvalidInput(format!("unsupported URL: {url}"));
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
    let host = authority.host().trim_matches(['[', ']']).to_string();
    if host.is_empty() {
        return Err(bad());
    }
    let explicit_port = authority.port_u16();
    Ok(ParsedTarget {
        secure,
        host,
        port: explicit_port.unwrap_or(if secure { 443 } else { 80 }),
        explicit_port,
        authority: authority.as_str().to_string(),
        path_and_query: uri
            .path_and_query()
            .map_or_else(|| "/".to_string(), |p| p.as_str().to_string()),
    })
}

/// Format `host:port`, bracketing raw IPv6 literals.
pub fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// `url` names a loopback host (and parses).
pub fn is_loopback_url(url: &str) -> bool {
    parse_url(url).is_ok_and(|target| is_loopback_host(&target.host))
}

/// Whether `host` refers to a loopback address (`localhost`, `127.0.0.0/8`, `::1`, or `::ffff:127.0.0.0/8`).
pub fn is_loopback_host(host: &str) -> bool {
    let clean = host.trim().trim_matches(['[', ']']).trim_end_matches('.');
    clean.eq_ignore_ascii_case("localhost")
        || clean.parse::<IpAddr>().is_ok_and(|ip| match ip {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
            }
        })
}

/// Whether `ip` is a loopback, private (RFC 1918), link-local, or IPv6 ULA/link-local peer.
pub fn is_local_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Whether `host` names a local network peer (`localhost`, `*.local`, or a local LAN IP).
pub fn is_lan_host(host: &str) -> bool {
    let clean = host
        .trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if clean == "localhost" || clean.ends_with(".local") {
        return true;
    }
    clean.parse::<IpAddr>().is_ok_and(is_local_lan_ip)
}

fn is_ipv6_link_local(addr: &Ipv6Addr) -> bool {
    (addr.segments()[0] & 0xffc0) == 0xfe80
}

/// Order resolved socket addresses so IPv4 is attempted first, then global/ULA IPv6, and
/// link-local IPv6 (`fe80::`) last, deduplicating while preserving relative order per bucket.
pub fn sort_connect_addrs(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut ranked: Vec<(u8, usize, SocketAddr)> = addrs
        .into_iter()
        .enumerate()
        .map(|(idx, addr)| {
            let bucket = match addr {
                SocketAddr::V4(_) => 0,
                SocketAddr::V6(v6) if !is_ipv6_link_local(v6.ip()) => 1,
                SocketAddr::V6(_) => 2,
            };
            (bucket, idx, addr)
        })
        .collect();
    ranked.sort_by_key(|(bucket, idx, _)| (*bucket, *idx));
    let mut out = Vec::with_capacity(ranked.len());
    for (_, _, addr) in ranked {
        if !out.contains(&addr) {
            out.push(addr);
        }
    }
    out
}

/// Whether an I/O error while connecting to `host` indicates a macOS Local Network privacy block.
pub fn is_local_network_block_io(host: &str, err: &std::io::Error) -> bool {
    if !is_lan_host(host) {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        if err.raw_os_error() == Some(65) {
            return true;
        }
    }
    err.kind() == ErrorKind::PermissionDenied
}

/// Format a TCP connection error, surfacing actionable macOS Local Network permission guidance
/// for LAN targets blocked with `EHOSTUNREACH` or `PermissionDenied`.
pub fn format_lan_connect_error(host: &str, connect_addr: &str, err: &std::io::Error) -> String {
    if is_local_network_block_io(host, err) {
        LOCAL_NETWORK_PERMISSION_MSG.to_string()
    } else {
        format!("Could not connect to {connect_addr}: {err}")
    }
}

/// Resolve and dial TCP with IPv4-first / link-local-last address ordering, `TCP_NODELAY`,
/// bounded per-address attempts, and actionable macOS Local Network diagnostics.
pub async fn connect_tcp(
    host: &str,
    port: u16,
    total_timeout: Duration,
) -> std::result::Result<TcpStream, String> {
    let connect_addr = format_host_port(host, port);
    let deadline = Instant::now() + total_timeout;

    let addrs = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!("Timed out resolving {connect_addr}"));
        }
        let resolved: Vec<SocketAddr> =
            timeout(remaining, tokio::net::lookup_host((host, port)))
                .await
                .map_err(|_| format!("Timed out resolving {connect_addr}"))?
                .map_err(|e| format_lan_connect_error(host, &connect_addr, &e))?
                .collect();
        sort_connect_addrs(resolved)
    };

    if addrs.is_empty() {
        return Err(format!("Could not resolve host '{host}'"));
    }

    let mut local_net_blocked = false;
    let mut last_err: Option<std::io::Error> = None;

    for (idx, addr) in addrs.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let has_more = idx + 1 < addrs.len();
        let attempt_budget = if has_more {
            remaining.min(Duration::from_millis(1_200))
        } else {
            remaining
        };
        match timeout(attempt_budget, TcpStream::connect(*addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(err)) => {
                if is_local_network_block_io(host, &err) {
                    local_net_blocked = true;
                }
                last_err = Some(err);
            }
            Err(_) => {}
        }
    }

    if local_net_blocked {
        return Err(LOCAL_NETWORK_PERMISSION_MSG.to_string());
    }
    if let Some(err) = last_err {
        return Err(format_lan_connect_error(host, &connect_addr, &err));
    }
    Err(format!("Timed out connecting to {connect_addr}"))
}

/// Resolve a `Location` header against the URL that returned it.
fn join(base: &str, location: &str) -> Result<String> {
    if location.starts_with("http://") || location.starts_with("https://") {
        return Ok(location.to_string());
    }
    let base = parse_url(base)?;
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
        let target = parse_url(&url)?;
        if !target.secure && !request.allow_remote_http && !is_loopback_host(&target.host) {
            return Err(LocalEngineError::InvalidInput(format!(
                "refusing an unencrypted download from {}",
                target.host
            )));
        }
        let response = timeout(request.timeout, send_once(&request, &target, bearer))
            .await
            .map_err(|_| LocalEngineError::Unavailable(format!("{} timed out", target.authority)))??;

        if response.status.is_redirection() && request.method == Method::GET {
            let location = response
                .headers
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| LocalEngineError::Unavailable("redirect without a location".into()))?;
            let next = join(&url, location)?;
            let next_target = parse_url(&next)?;
            if target.secure && !next_target.secure {
                return Err(LocalEngineError::Unavailable(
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
    Err(LocalEngineError::Unavailable("too many redirects".into()))
}

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

impl Connection for Box<dyn Io> {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

type ConnectError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug)]
struct LanSelfSignedVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for LanSelfSignedVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TlsTrust {
    Webpki,
    LanSelfSigned,
}

/// Shared outbound HTTP/TLS connector using `connect_tcp` (IPv4-first dialing + Local Network
/// diagnostics) and `tokio-rustls` (`webpki_roots` or LAN-only self-signed verification).
#[derive(Clone)]
pub struct OutboundConnector {
    connect_timeout: Duration,
    tls_trust: TlsTrust,
}

impl OutboundConnector {
    /// Connector verifying HTTPS certificates against `webpki_roots`.
    pub fn new(connect_timeout: Duration) -> Self {
        Self {
            connect_timeout,
            tls_trust: TlsTrust::Webpki,
        }
    }

    /// Connector allowing self-signed HTTPS certificates exclusively for local network hosts.
    pub fn lan_self_signed(connect_timeout: Duration) -> Self {
        Self {
            connect_timeout,
            tls_trust: TlsTrust::LanSelfSigned,
        }
    }
}

impl tower_service::Service<Uri> for OutboundConnector {
    type Response = TokioIo<Box<dyn Io>>;
    type Error = ConnectError;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Response, ConnectError>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<std::result::Result<(), ConnectError>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let connect_timeout = self.connect_timeout;
        let tls_trust = self.tls_trust;
        Box::pin(async move {
            let target = parse_url(&uri.to_string())?;
            if target.secure
                && matches!(tls_trust, TlsTrust::LanSelfSigned)
                && !is_lan_host(&target.host)
            {
                return Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "HTTPS self-signed casting is restricted to local network devices.",
                )
                .into());
            }
            let tcp = connect_tcp(&target.host, target.port, connect_timeout)
                .await
                .map_err(std::io::Error::other)?;
            let stream: Box<dyn Io> = if target.secure {
                let connector = match tls_trust {
                    TlsTrust::Webpki => webpki_tls_connector()?,
                    TlsTrust::LanSelfSigned => lan_tls_connector()?,
                };
                let server_name = ServerName::try_from(target.host.clone()).map_err(|_| {
                    std::io::Error::new(
                        ErrorKind::InvalidInput,
                        format!("Invalid TLS host '{}'", target.host),
                    )
                })?;
                let tls_stream = timeout(connect_timeout, connector.connect(server_name, tcp))
                    .await
                    .map_err(|_| {
                        std::io::Error::new(
                            ErrorKind::TimedOut,
                            format!("TLS handshake timed out with {}", target.authority),
                        )
                    })?
                    .map_err(|e| {
                        std::io::Error::other(format!(
                            "TLS handshake failed with {}: {e}",
                            target.authority
                        ))
                    })?;
                Box::new(tls_stream)
            } else {
                Box::new(tcp)
            };
            Ok(TokioIo::new(stream))
        })
    }
}

/// Error returned by [`OutboundClient::request`] with the deepest root-cause message extracted.
#[derive(Debug, Clone)]
pub struct OutboundError {
    pub is_connect: bool,
    pub message: String,
}

impl fmt::Display for OutboundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OutboundError {}

/// Connection-pooled HTTP/1.1 + TLS client shared across the engine, Inkling, Cast, and MCP clients.
#[derive(Clone)]
pub struct OutboundClient(Client<OutboundConnector, Full<Bytes>>);

impl OutboundClient {
    /// Process-wide pooled client using `webpki_roots` TLS verification.
    pub fn shared() -> Self {
        static CLIENT: OnceLock<OutboundClient> = OnceLock::new();
        CLIENT
            .get_or_init(|| Self::build(OutboundConnector::new(CONNECT_TIMEOUT)))
            .clone()
    }

    /// Process-wide pooled client for LAN peers (accepting self-signed TLS on LAN hosts only).
    pub fn shared_lan() -> Self {
        static LAN_CLIENT: OnceLock<OutboundClient> = OnceLock::new();
        LAN_CLIENT
            .get_or_init(|| Self::build(OutboundConnector::lan_self_signed(LAN_CONNECT_TIMEOUT)))
            .clone()
    }

    pub fn build(connector: OutboundConnector) -> Self {
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .build(connector);
        Self(client)
    }

    pub async fn request(
        &self,
        req: http::Request<Full<Bytes>>,
    ) -> std::result::Result<http::Response<Incoming>, OutboundError> {
        self.0.request(req).await.map_err(|e| {
            let mut cause: &dyn std::error::Error = &e;
            while let Some(source) = cause.source() {
                cause = source;
            }
            OutboundError {
                is_connect: e.is_connect(),
                message: cause.to_string(),
            }
        })
    }
}

/// Root certificates are loaded once per process.
fn webpki_tls_connector() -> Result<TlsConnector> {
    static TLS: OnceLock<TlsConnector> = OnceLock::new();
    if let Some(connector) = TLS.get() {
        return Ok(connector.clone());
    }
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| LocalEngineError::Internal(format!("TLS setup: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TLS
        .get_or_init(|| TlsConnector::from(Arc::new(config)))
        .clone())
}

/// LAN-only self-signed TLS connector, loaded once per process.
fn lan_tls_connector() -> Result<TlsConnector> {
    static LAN_TLS: OnceLock<TlsConnector> = OnceLock::new();
    if let Some(connector) = LAN_TLS.get() {
        return Ok(connector.clone());
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(LanSelfSignedVerifier {
        provider: Arc::clone(&provider),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| LocalEngineError::Internal(format!("TLS setup: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(LAN_TLS
        .get_or_init(|| TlsConnector::from(Arc::new(config)))
        .clone())
}

async fn send_once(
    request: &Request<'_>,
    target: &ParsedTarget,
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
        .map_err(|e| LocalEngineError::InvalidInput(format!("bad request: {e}")))?;

    let (parts, body) = OutboundClient::shared()
        .request(message)
        .await
        .map_err(|e| {
            LocalEngineError::Unavailable(if e.is_connect {
                format!("cannot reach {}: {}", target.authority, e.message)
            } else {
                format!("request to {} failed: {}", target.authority, e.message)
            })
        })?
        .into_parts();
    Ok(Response {
        status: parts.status,
        headers: parts.headers,
        body,
    })
}

/// Download `url` to `destination`, resuming from `destination.part` and checking size and
/// digest before the final name appears. `progress` receives the bytes present so far.
/// Transient failures are retried per [`RetryPolicy::DOWNLOAD`], each retry resuming the
/// `.part` file with `Range`. Plain `http://` to a LAN host needs `allow_remote_http`.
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
    let mut file = std::fs::File::open(part).map_err(LocalEngineError::io("open partial download"))?;
    let done = hasher
        .update_reader(&mut file)
        .map_err(LocalEngineError::io("read partial download"))?;
    Ok((hasher, done))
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
    let mut hasher = Sha256::new();
    let mut done = 0u64;

    // Re-hash what an earlier attempt left, so a resumed file is verified whole.
    // Gigabytes of hashing stay off the async workers.
    let existing = tokio::fs::metadata(&part).await.map(|m| m.len()).ok();
    if existing.is_some_and(|len| size.is_some_and(|total| len <= total)) {
        let path = part.clone();
        (hasher, done) = tokio::task::spawn_blocking(move || hash_partial(&path, hasher))
            .await
            .map_err(|e| LocalEngineError::Internal(format!("hash partial download: {e}")))??;
    }

    if size != Some(done) || done == 0 {
        let mut request = Request::get(url);
        request.range_from = (done > 0).then_some(done);
        request.allow_remote_http = allow_remote_http;
        let mut response = send(request).await?;
        if done > 0 && response.status == StatusCode::OK {
            // The server ignored the range: start over.
            hasher = Sha256::new();
            done = 0;
        } else if done > 0 && response.status == StatusCode::RANGE_NOT_SATISFIABLE {
            // What is on disk is not the start of this file: fetch it whole.
            tokio::fs::remove_file(&part)
                .await
                .map_err(LocalEngineError::io("discard a stale download"))?;
            return Err(LocalEngineError::Integrity("a partial download no longer matches its file".into()).into());
        } else if !response.status.is_success() {
            let why = format!("download failed with HTTP {}", response.status.as_u16());
            let error = match response.status {
                StatusCode::FORBIDDEN => LocalEngineError::Forbidden(why),
                _ => LocalEngineError::Unavailable(why),
            };
            return Err(Failure::status(response.status, &response.headers, error));
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(done > 0)
            .truncate(done == 0)
            .open(&part)
            .await
            .map_err(LocalEngineError::io("create download file"))?;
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
                .map_err(LocalEngineError::io("write download"))?;
            hasher.update(&chunk);
            done += chunk.len() as u64;
            progress(done);
            // More than was promised: no reason to fill the disk with it.
            if size.is_some_and(|total| done > total) {
                break;
            }
        }
        file.flush()
            .await
            .map_err(LocalEngineError::io("write download"))?;
    }

    let size_ok = size.is_none_or(|total| total == done);
    if !size_ok && size.is_some_and(|total| done < total) {
        // Keep the partial file: the next attempt resumes it.
        return Err(LocalEngineError::Unavailable("download was cut short".into()).into());
    }
    let digest_ok = sha256.is_none_or(|expected| expected.eq_ignore_ascii_case(&hasher.finish()));
    if !size_ok || !digest_ok {
        tokio::fs::remove_file(&part)
            .await
            .map_err(LocalEngineError::io("discard bad download"))?;
        return Err(LocalEngineError::Integrity(format!(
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
        .map_err(LocalEngineError::io("finish download"))?;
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
            matches!(err, LocalEngineError::InvalidInput(ref msg) if msg.contains("refusing an unencrypted download")),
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
            matches!(err, LocalEngineError::InvalidInput(ref msg) if msg.contains("refusing an unencrypted download")),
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
            matches!(err, LocalEngineError::Unavailable(ref msg) if msg.contains("timed out")),
            "{err:?}"
        );
        let _ = hold_tx.send(());
    }

    #[tokio::test]
    async fn download_with_retry_handles_503_stall_range_resume_and_401_permanent_fail() {
        let payload = b"0123456789abcdef";
        let mut hasher = Sha256::new();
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
            matches!(err, LocalEngineError::Unavailable(ref m) if m.contains("401")),
            "{err:?}"
        );
        assert_eq!(seen_ranges.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn collect_limited_body_enforces_size_limit_and_lan_client_blocks_non_lan_https() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let mut hold_rx = Some(hold_rx);
            for idx in 0..2 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let _ = read_request_head(&mut stream).await;
                if idx == 0 {
                    let body = "0123456789abcdef0123456789abcdef";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\npart")
                        .await;
                    if let Some(rx) = hold_rx.take() {
                        let _ = rx.await;
                    }
                }
            }
        });

        let client = OutboundClient::shared();
        let req1 = http::Request::builder()
            .method(Method::GET)
            .uri(format!("http://{addr}/large"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp1 = client.request(req1).await.unwrap();
        let too_large = collect_limited_body(resp1.into_body(), 16, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert_eq!(too_large, BodyReadError::TooLarge);

        let req2 = http::Request::builder()
            .method(Method::GET)
            .uri(format!("http://{addr}/stall"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp2 = client.request(req2).await.unwrap();
        let timed_out = collect_limited_body(resp2.into_body(), 64, Duration::from_millis(80))
            .await
            .unwrap_err();
        assert_eq!(timed_out, BodyReadError::TimedOut);
        let _ = hold_tx.send(());

        // Self-signed LAN TLS connector must refuse public hosts before any network dial.
        let req3 = http::Request::builder()
            .method(Method::GET)
            .uri("https://example.com/api/cast/info")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let lan_err = OutboundClient::shared_lan()
            .request(req3)
            .await
            .unwrap_err();
        assert!(
            lan_err.is_connect && lan_err.message.contains("local network devices"),
            "{lan_err:?}"
        );
    }
}
