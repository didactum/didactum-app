//! Mac-to-Mac LAN Cast Sender: discovers nearby Didactum receivers and AirPlay displays over
//! Bonjour (`_didactum-cast._tcp`, `_airplay._tcp`), pairs with PIN or persisted trust token, streams downscaled
//! screen frames (`<= 1280px` JPEG, adaptive ~5 fps active / 1 fps idle with byte-hash dedup),
//! and tears down immediately when stopped locally or remotely via `/api/cast/events` SSE.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use local_engine::http::{
    collect_limited_body, format_host_port, is_lan_host, BodyReadError, OutboundClient,
    LOCAL_NETWORK_PERMISSION_MSG,
};
#[cfg(test)]
use local_engine::http::{format_lan_connect_error, sort_connect_addrs};
use protocol::ApiError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::cast::{computer_name, AIRPLAY_SCREEN_MIRRORING_BIT, DEFAULT_CAST_PORT};
use crate::state::AppEvent;

pub const EVENT_CAST_SEND_STATUS: &str = "didactum:cast-send-status";

const DEFAULT_SOURCE: &str = "display";
const ACTIVE_FRAME_INTERVAL: Duration = Duration::from_millis(200);
const IDLE_FRAME_INTERVAL: Duration = Duration::from_millis(1_000);
const ACTIVE_HOLD_DURATION: Duration = Duration::from_millis(1_200);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_millis(2_500);
const DISCOVERY_BROWSE_TIMEOUT: Duration = Duration::from_millis(2_500);
const DISCOVERY_LOOKUP_TIMEOUT: Duration = Duration::from_millis(1_200);
const MAX_DISCOVERED_PEERS: usize = 16;
/// AirPlay instances resolved before filtering: speakers take slots too.
const MAX_AIRPLAY_INSTANCES: usize = 32;
const DIDACTUM_SERVICE: &str = "_didactum-cast._tcp";
const AIRPLAY_SERVICE: &str = "_airplay._tcp";
/// `kDNSServiceErr_PolicyDenied`: Bonjour refused this app Local Network access.
const DNSSD_POLICY_DENIED: &str = "-65570";
const MAX_FRAME_DIM: u32 = 1280;
const MAX_HTTP_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CastPeer {
    pub name: String,
    pub url: String,
    pub host: String,
    pub port: u16,
    pub https: bool,
}

/// A TV, projector or Mac that accepts AirPlay Screen Mirroring.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AirPlayDisplay {
    pub name: String,
    pub host: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CastDiscoveryResult {
    pub peers: Vec<CastPeer>,
    pub airplay_displays: Vec<AirPlayDisplay>,
    pub local_network_blocked: bool,
    pub diagnostic: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CastSendStatus {
    pub sending: bool,
    pub target_name: Option<String>,
    pub target_url: Option<String>,
    pub source: String,
    pub frame_seq: u64,
    pub error: Option<String>,
    pub needs_pin: bool,
}

impl Default for CastSendStatus {
    fn default() -> Self {
        Self {
            sending: false,
            target_name: None,
            target_url: None,
            source: DEFAULT_SOURCE.to_string(),
            frame_seq: 0,
            error: None,
            needs_pin: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCastTarget {
    pub base_url: String,
    pub host: String,
    pub port: u16,
    pub https: bool,
    pub embedded_pin: Option<String>,
}

/// Normalizes a user-supplied target (`host:port`, `host`, `http://...`, or full `/cast?pin=...` URL).
pub fn parse_cast_target(raw: &str) -> Result<ParsedCastTarget, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("Target address cannot be empty."));
    }

    let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else if trimmed.contains("://") {
        return Err(ApiError::bad_request(
            "Target address must use http:// or https://.",
        ));
    } else {
        (false, trimmed)
    };

    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    let authority = authority.trim();
    if authority.is_empty() {
        return Err(ApiError::bad_request("Target host cannot be empty."));
    }

    let (host, port) = if authority.starts_with('[') {
        let Some(end) = authority.find(']') else {
            return Err(ApiError::bad_request("Invalid IPv6 host in target address."));
        };
        let host_inner = &authority[1..end];
        let after = &authority[end + 1..];
        let port = if let Some(port_str) = after.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .map_err(|_| ApiError::bad_request("Invalid port number in target address."))?
        } else if after.is_empty() {
            DEFAULT_CAST_PORT
        } else {
            return Err(ApiError::bad_request("Invalid target address format."));
        };
        (host_inner.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| ApiError::bad_request("Invalid port number in target address."))?;
        (h.trim().to_string(), port)
    } else {
        (authority.to_string(), DEFAULT_CAST_PORT)
    };

    if port == 0 {
        return Err(ApiError::bad_request("Port number must be between 1 and 65535."));
    }
    if host.is_empty()
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ApiError::bad_request("Invalid target host."));
    }

    let embedded_pin = path_and_query
        .split_once('?')
        .map(|(_, q)| q)
        .and_then(|q| {
            q.split('&').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                if k == "pin" {
                    let digits: String = v.chars().filter(|c| c.is_ascii_digit()).take(6).collect();
                    (digits.len() == 6).then_some(digits)
                } else {
                    None
                }
            })
        });

    let scheme = if https { "https" } else { "http" };
    let base_url = format!("{scheme}://{}", format_host_port(&host, port));

    Ok(ParsedCastTarget {
        base_url,
        host,
        port,
        https,
        embedded_pin,
    })
}

async fn send_http_once(
    target: &ParsedCastTarget,
    use_https: bool,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
    req_timeout: Duration,
) -> Result<(StatusCode, Vec<u8>), String> {
    if use_https && !is_lan_host(&target.host) {
        return Err("HTTPS self-signed casting is restricted to local network devices.".to_string());
    }
    let proto_label = if use_https { "HTTPS" } else { "HTTP" };
    let scheme = if use_https { "https" } else { "http" };
    let url = format!(
        "{scheme}://{}{path}",
        format_host_port(&target.host, target.port)
    );

    let mut req_builder = Request::builder().method(method).uri(&url);
    for (k, v) in headers {
        req_builder = req_builder.header(*k, *v);
    }
    let req = req_builder
        .body(Full::new(Bytes::from(body)))
        .map_err(|e| format!("Failed to build HTTP request: {e}"))?;

    let resp = timeout(req_timeout, OutboundClient::shared_lan().request(req))
        .await
        .map_err(|_| "Request timed out".to_string())?
        .map_err(|e| {
            if e.is_connect {
                e.message
            } else {
                format!("{proto_label} request failed: {}", e.message)
            }
        })?;

    let status = resp.status();
    let bytes = collect_limited_body(resp.into_body(), MAX_HTTP_RESPONSE_BYTES, req_timeout)
        .await
        .map_err(|err| match err {
            BodyReadError::TimedOut => "Response body timed out".to_string(),
            BodyReadError::TooLarge | BodyReadError::Transport(_) => {
                format!("Failed to read {proto_label} response: {err}")
            }
        })?;
    Ok((status, bytes.to_vec()))
}

async fn send_http(
    target: &ParsedCastTarget,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
    req_timeout: Duration,
) -> Result<(StatusCode, Vec<u8>), String> {
    let first = send_http_once(
        target,
        target.https,
        method.clone(),
        path,
        headers,
        body.clone(),
        req_timeout,
    )
    .await;
    if first.is_ok() {
        return first;
    }
    // Auto-fallback between HTTPS and HTTP for LAN receivers if one transport fails.
    if target.https && is_lan_host(&target.host) {
        if let Ok(fallback) =
            send_http_once(target, false, method, path, headers, body, req_timeout).await
        {
            return Ok(fallback);
        }
    }
    first
}

/// Streams `GET /api/cast/events` SSE until the receiver sends `event: stop` / `event: ended`,
/// or `stop_rx` signals local teardown. Returns `true` when the remote receiver stopped the cast.
async fn listen_for_receiver_stop(
    target: ParsedCastTarget,
    auth_token: Option<String>,
    auth_pin: Option<String>,
    mut stop_rx: watch::Receiver<bool>,
) -> bool {
    if target.https && !is_lan_host(&target.host) {
        return false;
    }
    let query = if let Some(ref tok) = auth_token {
        format!("/api/cast/events?token={tok}")
    } else if let Some(ref pin) = auth_pin {
        format!("/api/cast/events?pin={pin}")
    } else {
        "/api/cast/events".to_string()
    };
    let url = format!("{}{query}", target.base_url);

    let mut req_builder = Request::builder()
        .method(Method::GET)
        .uri(&url)
        .header("accept", "text/event-stream");
    if let Some(ref tok) = auth_token {
        req_builder = req_builder.header("x-cast-token", tok.as_str());
    }
    if let Some(ref pin) = auth_pin {
        req_builder = req_builder.header("x-cast-pin", pin.as_str());
    }
    let Ok(req) = req_builder.body(Full::new(Bytes::new())) else {
        return false;
    };

    let client = OutboundClient::shared_lan();
    let resp = tokio::select! {
        _ = stop_rx.changed() => return false,
        res = timeout(HTTP_REQUEST_TIMEOUT, client.request(req)) => match res {
            Ok(Ok(r)) => r,
            _ => return false,
        },
    };
    if !resp.status().is_success() {
        return false;
    }
    let mut body = resp.into_body();
    let mut buf = String::new();
    loop {
        let frame = tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    return false;
                }
                continue;
            }
            next = body.frame() => next,
        };
        match frame {
            Some(Ok(f)) => {
                if let Some(chunk) = f.data_ref() {
                    buf.push_str(&String::from_utf8_lossy(chunk));
                    if sse_buffer_contains_stop(&buf) {
                        return true;
                    }
                    trim_sse_buffer_utf8_safe(&mut buf);
                }
            }
            Some(Err(_)) | None => {
                // Clean SSE stream closure after receiver stop() also signals stop.
                return !*stop_rx.borrow();
            }
        }
    }
}

fn trim_sse_buffer_utf8_safe(buf: &mut String) {
    if buf.len() > 8192 {
        let mut tail_start = buf.len().saturating_sub(1024);
        while tail_start < buf.len() && !buf.is_char_boundary(tail_start) {
            tail_start += 1;
        }
        *buf = buf[tail_start..].to_string();
    }
}

fn sse_buffer_contains_stop(buf: &str) -> bool {
    for line in buf.lines() {
        let trimmed = line.trim();
        if trimmed == "event: stop" || trimmed == "event: ended" {
            return true;
        }
        if let Some(data) = trimmed.strip_prefix("data:") {
            if let Ok(val) = serde_json::from_str::<Value>(data.trim()) {
                if val
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t == "stop" || t == "ended")
                    || val
                        .get("reason")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r == "stopped")
                {
                    return true;
                }
            }
        }
    }
    false
}

/* ---------------- Bonjour Discovery (Didactum receivers + AirPlay displays) ---------------- */

/// Parses `dns-sd -B <service> local` stdout into unique active instance names.
pub fn parse_dnssd_browse_output(stdout: &str, service: &str) -> Vec<String> {
    // Bonjour reports each network interface separately, so a name stays until all drop it.
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for line in stdout.lines() {
        // Columns: Timestamp  A/R  Flags  if  Domain  Service Type  Instance Name
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 7 || !matches!(parts[1], "Add" | "Rmv") {
            continue;
        }
        // Everything after the service type is the instance name, spaces included.
        let Some((_, after)) = line.split_once(service) else {
            continue;
        };
        let instance = after.trim_start_matches('.').trim();
        if instance.is_empty() {
            continue;
        }
        let entry = (instance, parts[3]);
        if parts[1] == "Rmv" {
            seen.retain(|e| *e != entry);
        } else if !seen.contains(&entry) {
            seen.push(entry);
        }
    }
    let mut names: Vec<String> = Vec::new();
    for (name, _) in seen {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// One place a Bonjour instance answers, with what its TXT record says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnssdEndpoint {
    pub host: String,
    pub port: u16,
    /// LAN IPv4 from the `ip=` TXT key.
    pub txt_ip: Option<String>,
    /// The AirPlay `features=` Screen Mirroring bit, when the record has one.
    pub screen_mirroring: Option<bool>,
}

/// Parses `dns-sd -L <name> <service> local` stdout into every distinct `(host, port)` it lists.
/// One instance can answer on several hosts and interfaces; each TXT line follows its host line.
pub fn parse_dnssd_lookup_details(stdout: &str) -> Vec<DnssdEndpoint> {
    let mut found: Vec<DnssdEndpoint> = Vec::new();
    let mut current: Option<usize> = None;
    for line in stdout.lines() {
        if let Some((_, rest)) = line.split_once("can be reached at ") {
            current = parse_host_port(rest).map(|(host, port)| {
                found
                    .iter()
                    .position(|e| e.port == port && e.host.eq_ignore_ascii_case(&host))
                    .unwrap_or_else(|| {
                        found.push(DnssdEndpoint {
                            host,
                            port,
                            txt_ip: None,
                            screen_mirroring: None,
                        });
                        found.len() - 1
                    })
            });
            continue;
        }
        let Some(endpoint) = current.and_then(|i| found.get_mut(i)) else {
            continue;
        };
        for tok in line.split_whitespace() {
            if let Some(v4) = tok
                .strip_prefix("ip=")
                .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
                .filter(|v4| !v4.is_loopback() && !v4.is_unspecified())
            {
                endpoint.txt_ip = Some(v4.to_string());
            } else if let Some(features) = tok.strip_prefix("features=") {
                // `0x<low 32 bits>[,0x<high 32 bits>]`; the mirroring bit is in the low word.
                let low = features.split(',').next().unwrap_or_default();
                endpoint.screen_mirroring = u64::from_str_radix(low.trim_start_matches("0x"), 16)
                    .ok()
                    .map(|bits| bits & AIRPLAY_SCREEN_MIRRORING_BIT != 0);
            }
        }
    }
    found
}

/// The `host.:port` token that follows `can be reached at `.
fn parse_host_port(rest: &str) -> Option<(String, u16)> {
    let (raw_host, raw_port) = rest.split_whitespace().next()?.rsplit_once(':')?;
    let port = raw_port.parse::<u16>().ok().filter(|p| *p > 0)?;
    let host = raw_host.trim_end_matches('.');
    (!host.is_empty()).then(|| (host.to_string(), port))
}

#[cfg(target_os = "macos")]
async fn run_bounded_dnssd(args: Vec<String>, budget: Duration) -> String {
    use tokio::io::AsyncReadExt;

    let Ok(mut child) = tokio::process::Command::new("/usr/bin/dns-sd")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    else {
        return String::new();
    };

    let mut stdout = child.stdout.take();
    let mut collected = Vec::new();
    let read_fut = async {
        if let Some(ref mut out) = stdout {
            let mut chunk = [0u8; 2048];
            loop {
                match out.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        collected.extend_from_slice(&chunk[..n]);
                        if collected.len() >= 32 * 1024 {
                            break;
                        }
                    }
                }
            }
        }
    };
    let _ = timeout(budget, read_fut).await;
    let _ = child.kill().await;
    // `dns-sd` reports refusals such as a Local Network denial on stderr.
    if let Some(err) = child.stderr.take() {
        let _ = timeout(
            Duration::from_millis(200),
            err.take(4 * 1024).read_to_end(&mut collected),
        )
        .await;
    }
    let _ = timeout(Duration::from_millis(200), child.wait()).await;
    String::from_utf8_lossy(&collected).into_owned()
}

fn local_hostname_lower() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/sbin/scutil")
            .args(["--get", "LocalHostName"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_ascii_lowercase();
                if !s.is_empty() {
                    return Some(format!("{s}.local"));
                }
            }
        }
    }
    None
}

fn local_device_label() -> String {
    computer_name().unwrap_or_else(|| "Didactum Mac".to_string())
}

fn is_self_receiver(
    host: &str,
    port: u16,
    local_receiver_port: Option<u16>,
    local_lan_ip: Option<&str>,
    local_host_mdns: Option<&str>,
) -> bool {
    let Some(my_port) = local_receiver_port else {
        return false;
    };
    if port != my_port {
        return false;
    }
    let clean = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if clean == "localhost" || clean == "127.0.0.1" || clean == "::1" {
        return true;
    }
    if local_lan_ip.is_some_and(|ip| ip.eq_ignore_ascii_case(&clean)) {
        return true;
    }
    if local_host_mdns.is_some_and(|h| h.eq_ignore_ascii_case(&clean)) {
        return true;
    }
    false
}

/// Probes `GET /api/cast/info` on a candidate `(host, port)` to confirm it is a running Didactum
/// receiver and fetch its friendly `displayName`. The error says why it could not be reached.
pub async fn probe_cast_peer(host: &str, port: u16, fallback_name: &str) -> Result<CastPeer, String> {
    let base_url = format!("http://{}", format_host_port(host, port));
    let target = ParsedCastTarget {
        base_url: base_url.clone(),
        host: host.to_string(),
        port,
        https: false,
        embedded_pin: None,
    };
    let (status, body) = send_http(&target, Method::GET, "/api/cast/info", &[], Vec::new(), PROBE_TIMEOUT)
        .await?;
    if !status.is_success() {
        return Err(format!("Receiver returned HTTP {}", status.as_u16()));
    }
    let info: Value = serde_json::from_slice(&body).map_err(|e| format!("Unreadable reply: {e}"))?;
    if info.get("running").and_then(Value::as_bool) == Some(false) {
        return Err("Receiver is not running.".to_string());
    }
    let name = info
        .get("displayName")
        .or_else(|| info.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_string();
    let https = info
        .get("httpsAvailable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(CastPeer {
        name,
        url: base_url,
        host: host.to_string(),
        port,
        https,
    })
}

type LanFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

#[cfg(any(target_os = "macos", test))]
type DnssdRun = Box<dyn Fn(Vec<String>, Duration) -> LanFuture<String> + Send + Sync>;
#[cfg(any(target_os = "macos", test))]
type PeerProbe =
    Arc<dyn Fn(String, u16, String) -> LanFuture<Result<CastPeer, String>> + Send + Sync>;

/// The network as discovery sees it; tests answer with captured `dns-sd` output.
#[cfg(any(target_os = "macos", test))]
struct Lan {
    dnssd: DnssdRun,
    probe: PeerProbe,
    send_blocked: Box<dyn Fn() -> LanFuture<bool> + Send + Sync>,
}

/// How this Mac appears on the network, so it never lists itself.
#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct ThisMac {
    receiver_port: Option<u16>,
    lan_ip: Option<String>,
    mdns_host: Option<String>,
    /// Its receiver's advertised name and its computer name.
    names: Vec<String>,
}

/// Finds nearby Didactum receivers and AirPlay displays, excluding this Mac.
pub async fn discover_nearby(
    local_receiver_port: Option<u16>,
    local_lan_ip: Option<String>,
    local_display_name: String,
) -> CastDiscoveryResult {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (local_receiver_port, local_lan_ip, local_display_name);
        CastDiscoveryResult::default()
    }

    #[cfg(target_os = "macos")]
    {
        let (mdns_host, computer) =
            tokio::task::spawn_blocking(|| (local_hostname_lower(), computer_name()))
                .await
                .unwrap_or_default();
        let lan = Lan {
            dnssd: Box::new(|args, budget| Box::pin(run_bounded_dnssd(args, budget))),
            probe: Arc::new(|host, port, name| Box::pin(probe_preferring_ipv4(host, port, name))),
            send_blocked: Box::new(|| Box::pin(lan_send_blocked())),
        };
        let this_mac = ThisMac {
            receiver_port: local_receiver_port,
            lan_ip: local_lan_ip,
            mdns_host,
            names: std::iter::once(local_display_name).chain(computer).collect(),
        };
        discover_with(lan, this_mac).await
    }
}

/// Probes a peer and, when it was named by host, swaps in its IPv4 address so starting a cast
/// skips mDNS re-resolution.
#[cfg(target_os = "macos")]
async fn probe_preferring_ipv4(host: String, port: u16, name: String) -> Result<CastPeer, String> {
    let mut peer = probe_cast_peer(&host, port, &name).await?;
    if host.parse::<IpAddr>().is_err() {
        if let Ok(Ok(addrs)) = timeout(
            Duration::from_millis(400),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        {
            if let Some(v4) = addrs.into_iter().find_map(|sa| match sa {
                SocketAddr::V4(v4) if !v4.ip().is_loopback() => Some(v4.ip().to_string()),
                _ => None,
            }) {
                peer.url = format!("http://{}", format_host_port(&v4, port));
                peer.host = v4;
            }
        }
    }
    Ok(peer)
}

/// Whether macOS refuses this app's local network traffic, which Bonjour can report as plain
/// silence: a refused app gets `EHOSTUNREACH` even for an empty datagram to the mDNS group.
#[cfg(target_os = "macos")]
async fn lan_send_blocked() -> bool {
    // Offline, the same error only means there is no network to reach.
    let lan_ip = tokio::task::spawn_blocking(crate::cast::detect_lan_ipv4)
        .await
        .unwrap_or(Ipv4Addr::LOCALHOST);
    if !lan_ip.is_private() && !lan_ip.is_link_local() {
        return false;
    }
    let Ok(socket) = tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await else {
        return false;
    };
    let sent = socket.send_to(&[], (Ipv4Addr::new(224, 0, 0, 251), 5353)).await;
    sent.is_err_and(|err| local_engine::http::is_local_network_block_io("mdns.local", &err))
}

#[cfg(any(target_os = "macos", test))]
async fn resolve_instances(
    lan: &Lan,
    service: &'static str,
    instances: Vec<String>,
) -> Vec<(String, Vec<DnssdEndpoint>)> {
    let mut lookups = JoinSet::new();
    for name in instances {
        let args = vec!["-L".into(), name.clone(), service.into(), "local".into()];
        let out = (lan.dnssd)(args, DISCOVERY_LOOKUP_TIMEOUT);
        lookups.spawn(async move { (name, parse_dnssd_lookup_details(&out.await)) });
    }
    let mut resolved = lookups.join_all().await;
    resolved.sort_by_key(|(name, _)| name.to_lowercase());
    resolved
}

#[cfg(any(target_os = "macos", test))]
async fn discover_with(lan: Lan, this_mac: ThisMac) -> CastDiscoveryResult {
    let browse = |service: &str| {
        let args = vec!["-B".into(), service.into(), "local".into()];
        (lan.dnssd)(args, DISCOVERY_BROWSE_TIMEOUT)
    };
    let (didactum_out, airplay_out) =
        tokio::join!(browse(DIDACTUM_SERVICE), browse(AIRPLAY_SERVICE));
    let mut blocked = [&didactum_out, &airplay_out]
        .iter()
        .any(|out| out.contains(DNSSD_POLICY_DENIED));

    let mut didactum = parse_dnssd_browse_output(&didactum_out, DIDACTUM_SERVICE);
    let mut airplay = parse_dnssd_browse_output(&airplay_out, AIRPLAY_SERVICE);
    // Didactum receivers also answer on `_airplay._tcp`; they belong in the Didactum list only.
    airplay.retain(|name| !didactum.contains(name) && !this_mac.names.contains(name));
    didactum.truncate(MAX_DISCOVERED_PEERS);
    airplay.truncate(MAX_AIRPLAY_INSTANCES);
    let (didactum, airplay) = tokio::join!(
        resolve_instances(&lan, DIDACTUM_SERVICE, didactum),
        resolve_instances(&lan, AIRPLAY_SERVICE, airplay),
    );

    let is_self = |host: &str, port: u16| {
        is_self_receiver(
            host,
            port,
            this_mac.receiver_port,
            this_mac.lan_ip.as_deref(),
            this_mac.mdns_host.as_deref(),
        )
    };
    let mut candidates: Vec<(String, DnssdEndpoint)> = Vec::new();
    for (name, endpoints) in didactum {
        for endpoint in endpoints {
            if is_self(&endpoint.host, endpoint.port)
                || endpoint.txt_ip.as_deref().is_some_and(|ip| is_self(ip, endpoint.port))
            {
                continue;
            }
            let known = candidates.iter().any(|(_, c)| {
                c.port == endpoint.port
                    && (c.host.eq_ignore_ascii_case(&endpoint.host)
                        || (endpoint.txt_ip.is_some() && c.txt_ip == endpoint.txt_ip))
            });
            if !known {
                candidates.push((name.clone(), endpoint));
            }
        }
    }

    let mut probes = JoinSet::new();
    for (name, endpoint) in candidates {
        let probe = Arc::clone(&lan.probe);
        probes.spawn(async move {
            let by_ip = match endpoint.txt_ip {
                Some(ip) => Some(probe(ip, endpoint.port, name.clone()).await),
                None => None,
            };
            match by_ip {
                Some(Ok(peer)) => Ok(peer),
                Some(Err(ip_err)) => probe(endpoint.host, endpoint.port, name).await.map_err(|err| {
                    if ip_err.contains(LOCAL_NETWORK_PERMISSION_MSG) {
                        ip_err
                    } else {
                        err
                    }
                }),
                None => probe(endpoint.host, endpoint.port, name).await,
            }
        });
    }
    let mut peers: Vec<CastPeer> = Vec::new();
    while let Some(res) = probes.join_next().await {
        match res {
            Ok(Ok(peer)) => {
                if !peers.iter().any(|p| p.url == peer.url) {
                    peers.push(peer);
                }
            }
            Ok(Err(err)) => {
                blocked |= err.contains(LOCAL_NETWORK_PERMISSION_MSG);
                tracing::debug!(error = %err, "cast peer did not answer");
            }
            Err(err) => tracing::debug!(error = %err, "cast peer probe did not finish"),
        }
    }
    peers.sort_by_key(|p| p.name.to_lowercase());

    let airplay_displays = airplay
        .into_iter()
        .filter_map(|(name, endpoints)| {
            let own = endpoints.iter().any(|e| {
                this_mac
                    .mdns_host
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(&e.host))
            });
            // Speakers advertise AirPlay without the Screen Mirroring bit.
            let display = endpoints.iter().find(|e| e.screen_mirroring != Some(false))?;
            (!own).then(|| AirPlayDisplay {
                name,
                host: display.host.clone(),
            })
        })
        .take(MAX_DISCOVERED_PEERS)
        .collect();

    // A receiver that answered proves access, so one stale record's "no route" raises nothing.
    let local_network_blocked = peers.is_empty() && (blocked || (lan.send_blocked)().await);
    CastDiscoveryResult {
        peers,
        airplay_displays,
        local_network_blocked,
        diagnostic: local_network_blocked.then(|| LOCAL_NETWORK_PERMISSION_MSG.to_string()),
    }
}

/* ---------------- Screen Capture & Sender Session ---------------- */

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

type Frame = Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>>;
type FrameCapturer = Arc<dyn Fn() -> Frame + Send + Sync>;

/// Longest one screen grab may take before the cast stops with an error.
#[cfg(target_os = "macos")]
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(15);

fn default_screen_capturer(source: &str) -> FrameCapturer {
    let _mode = source.to_string();
    let tmp_path = std::env::temp_dir().join(format!(
        "didactum-cast-send-{}.jpg",
        uuid::Uuid::new_v4().simple()
    ));
    let guard = Arc::new(TempFileGuard(tmp_path.clone()));
    Arc::new(move || {
        let guard = Arc::clone(&guard);
        Box::pin(capture_screen(guard))
    })
}

#[cfg(target_os = "macos")]
async fn capture_screen(file: Arc<TempFileGuard>) -> Result<Vec<u8>, String> {
    let mut command = tokio::process::Command::new("/usr/sbin/screencapture");
    command
        .args(["-x", "-t", "jpg", "-C"])
        .arg(&file.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = crate::cli_sandbox::status_within(command, CAPTURE_TIMEOUT)
        .await
        .map_err(|e| format!("Failed to run screencapture: {e}"))?;
    if !status.success() {
        return Err(
            "Screen capture failed — grant Screen Recording permission in System Settings."
                .to_string(),
        );
    }
    tokio::task::spawn_blocking(move || {
        let raw = std::fs::read(&file.0)
            .map_err(|e| format!("Failed to read captured screen frame: {e}"))?;
        if raw.is_empty() {
            return Err("Captured screen frame was empty.".to_string());
        }
        tutor::normalize_image_to_jpeg(&raw, MAX_FRAME_DIM)
            .map_err(|e| format!("Failed to normalize screen frame: {e}"))
    })
    .await
    .map_err(|e| format!("Failed to normalize screen frame: {e}"))?
}

#[cfg(not(target_os = "macos"))]
async fn capture_screen(_file: Arc<TempFileGuard>) -> Result<Vec<u8>, String> {
    Err("Screen casting from this device requires macOS.".to_string())
}

struct ActiveSender {
    target: ParsedCastTarget,
    auth_token: Option<String>,
    auth_pin: Option<String>,
    device_name: String,
    stop_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub struct CastSender {
    status: Arc<Mutex<CastSendStatus>>,
    trust_tokens: Arc<Mutex<HashMap<String, String>>>,
    active: tokio::sync::Mutex<Option<ActiveSender>>,
    generation: Arc<AtomicU64>,
    event_tx: broadcast::Sender<AppEvent>,
}

impl Drop for CastSender {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut slot) = self.active.try_lock() {
            if let Some(session) = slot.take() {
                let _ = session.stop_tx.send(true);
                session.task.abort();
            }
        }
    }
}

impl CastSender {
    pub fn new(event_tx: broadcast::Sender<AppEvent>) -> Self {
        Self {
            status: Arc::new(Mutex::new(CastSendStatus::default())),
            trust_tokens: Arc::new(Mutex::new(HashMap::new())),
            active: tokio::sync::Mutex::new(None),
            generation: Arc::new(AtomicU64::new(0)),
            event_tx,
        }
    }

    pub fn status(&self) -> CastSendStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_status_and_emit(&self, next: CastSendStatus) -> CastSendStatus {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = next.clone();
        let _ = self.event_tx.send(AppEvent::CastSendStatus(next.clone()));
        next
    }

    fn is_superseded(&self, gen_id: u64) -> bool {
        self.generation.load(Ordering::SeqCst) != gen_id
    }

    fn set_status_if_current(&self, gen_id: u64, next: CastSendStatus) -> CastSendStatus {
        if self.is_superseded(gen_id) {
            return self.status();
        }
        self.set_status_and_emit(next)
    }

    /// Starts casting this Mac's screen to the target Didactum receiver.
    /// Returns `{ sending: false, needsPin: true }` cleanly if the receiver requires a 6-digit PIN.
    pub async fn start(
        &self,
        url: &str,
        target_name: Option<String>,
        pin: Option<String>,
        source: Option<String>,
    ) -> Result<CastSendStatus, ApiError> {
        let source_val = source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SOURCE)
            .to_string();
        let capturer = default_screen_capturer(&source_val);
        self.start_with_capturer(url, target_name, pin, Some(source_val), capturer)
            .await
    }

    async fn start_with_capturer(
        &self,
        url: &str,
        target_name: Option<String>,
        pin: Option<String>,
        source: Option<String>,
        capturer: FrameCapturer,
    ) -> Result<CastSendStatus, ApiError> {
        let target = parse_cast_target(url)?;
        let source_val = source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SOURCE)
            .to_string();

        // Claim a monotonic generation so any overlapping start()/stop() supersedes older attempts.
        let my_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;

        // Stop any existing send session cleanly first (without advancing past `my_gen`).
        self.stop_active_session().await;
        if self.is_superseded(my_gen) {
            return Ok(self.status());
        }

        // 1. Probe /api/cast/info to verify reachability and discover the receiver's display name.
        let (info_status, info_body) = send_http(
            &target,
            Method::GET,
            "/api/cast/info",
            &[],
            Vec::new(),
            HTTP_REQUEST_TIMEOUT,
        )
        .await
        .map_err(|err| {
            let st = CastSendStatus {
                sending: false,
                target_name: target_name.clone(),
                target_url: Some(target.base_url.clone()),
                source: source_val.clone(),
                frame_seq: 0,
                error: Some(err.clone()),
                needs_pin: false,
            };
            self.set_status_if_current(my_gen, st);
            ApiError::unavailable(err)
        })?;

        if self.is_superseded(my_gen) {
            return Ok(self.status());
        }

        if !info_status.is_success() {
            let msg = format!(
                "Receiver at {} returned HTTP {}",
                target.base_url,
                info_status.as_u16()
            );
            let st = CastSendStatus {
                sending: false,
                target_name,
                target_url: Some(target.base_url.clone()),
                source: source_val,
                frame_seq: 0,
                error: Some(msg.clone()),
                needs_pin: false,
            };
            self.set_status_if_current(my_gen, st);
            return Err(ApiError::unavailable(msg));
        }

        let info_json = serde_json::from_slice::<Value>(&info_body).unwrap_or(Value::Null);
        let resolved_name = target_name
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                info_json
                    .get("displayName")
                    .or_else(|| info_json.get("name"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| target.host.clone());
        let requires_pin = info_json
            .get("requiresPin")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let device_name = tokio::task::spawn_blocking(local_device_label)
            .await
            .unwrap_or_else(|_| "Didactum Mac".to_string());

        let clean_pin = pin
            .or_else(|| target.embedded_pin.clone())
            .map(|p| p.chars().filter(|c| c.is_ascii_digit()).take(6).collect::<String>())
            .filter(|p| !p.is_empty());

        let target_key = format!("{}:{}", target.host.to_ascii_lowercase(), target.port);
        let cached_trust = self
            .trust_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&target_key)
            .cloned();

        // 2. Pair via POST /api/cast/verify (fallback /api/cast/pair) if PIN/trust token applies.
        let mut session_token: Option<String> = None;
        let mut active_pin: Option<String> = None;

        if requires_pin {
            // Try cached trust token first when no explicit PIN was entered.
            let mut authed = false;
            if clean_pin.is_none() {
                if let Some(ref trust) = cached_trust {
                    let payload = json!({
                        "trustToken": trust,
                        "deviceName": device_name,
                    })
                    .to_string()
                    .into_bytes();
                    if let Ok((st, body)) = post_pair(
                        &target,
                        &[
                            ("content-type", "application/json"),
                            ("x-cast-token", trust.as_str()),
                            ("x-cast-device", device_name.as_str()),
                        ],
                        payload,
                    )
                    .await
                    {
                        if st.is_success() {
                            let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                            session_token = parsed
                                .get("sessionToken")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| Some(trust.clone()));
                            authed = true;
                        } else if st == StatusCode::UNAUTHORIZED {
                            self.trust_tokens
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .remove(&target_key);
                        }
                    }
                }
            }

            if !authed {
                if let Some(ref p) = clean_pin {
                    let payload = json!({
                        "pin": p,
                        "deviceName": device_name,
                    })
                    .to_string()
                    .into_bytes();
                    let (st, body) = post_pair(
                        &target,
                        &[
                            ("content-type", "application/json"),
                            ("x-cast-pin", p.as_str()),
                            ("x-cast-device", device_name.as_str()),
                        ],
                        payload,
                    )
                    .await
                    .map_err(ApiError::unavailable)?;
                    if st == StatusCode::UNAUTHORIZED {
                        let status = CastSendStatus {
                            sending: false,
                            target_name: Some(resolved_name),
                            target_url: Some(target.base_url.clone()),
                            source: source_val,
                            frame_seq: 0,
                            error: Some("Invalid PIN — check the 6-digit PIN on the receiving Mac.".to_string()),
                            needs_pin: true,
                        };
                        return Ok(self.set_status_if_current(my_gen, status));
                    }
                    if !st.is_success() {
                        let msg = format!("Pairing failed with HTTP {}", st.as_u16());
                        let status = CastSendStatus {
                            sending: false,
                            target_name: Some(resolved_name),
                            target_url: Some(target.base_url.clone()),
                            source: source_val,
                            frame_seq: 0,
                            error: Some(msg.clone()),
                            needs_pin: false,
                        };
                        self.set_status_if_current(my_gen, status);
                        return Err(ApiError::unavailable(msg));
                    }
                    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                    if let Some(tok) = parsed.get("trustToken").and_then(Value::as_str) {
                        self.trust_tokens
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(target_key.clone(), tok.to_string());
                    }
                    session_token = parsed
                        .get("sessionToken")
                        .or_else(|| parsed.get("trustToken"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    active_pin = Some(p.clone());
                } else {
                    // Probe /api/cast/verify without credentials: returns clean needsPin: true on 401.
                    let payload = json!({ "deviceName": device_name })
                        .to_string()
                        .into_bytes();
                    let (st, body) = post_pair(
                        &target,
                        &[
                            ("content-type", "application/json"),
                            ("x-cast-device", device_name.as_str()),
                        ],
                        payload,
                    )
                    .await
                    .map_err(ApiError::unavailable)?;
                    if st == StatusCode::UNAUTHORIZED {
                        let status = CastSendStatus {
                            sending: false,
                            target_name: Some(resolved_name),
                            target_url: Some(target.base_url.clone()),
                            source: source_val,
                            frame_seq: 0,
                            error: None,
                            needs_pin: true,
                        };
                        return Ok(self.set_status_if_current(my_gen, status));
                    }
                    if !st.is_success() {
                        let msg = format!("Pairing failed with HTTP {}", st.as_u16());
                        let status = CastSendStatus {
                            sending: false,
                            target_name: Some(resolved_name),
                            target_url: Some(target.base_url.clone()),
                            source: source_val,
                            frame_seq: 0,
                            error: Some(msg.clone()),
                            needs_pin: false,
                        };
                        self.set_status_if_current(my_gen, status);
                        return Err(ApiError::unavailable(msg));
                    }
                    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                    session_token = parsed
                        .get("sessionToken")
                        .or_else(|| parsed.get("trustToken"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
            }
        }

        // 3. Authorized: hold the active slot lock while checking generation so a concurrent
        // start()/stop() can never leave an orphaned streaming task running in the background.
        let mut slot = self.active.lock().await;
        if self.is_superseded(my_gen) {
            return Ok(self.status());
        }
        if let Some(prev) = slot.take() {
            let _ = prev.stop_tx.send(true);
            prev.task.abort();
        }

        let initial_status = CastSendStatus {
            sending: true,
            target_name: Some(resolved_name.clone()),
            target_url: Some(target.base_url.clone()),
            source: source_val.clone(),
            frame_seq: 0,
            error: None,
            needs_pin: false,
        };
        self.set_status_and_emit(initial_status.clone());

        let (stop_tx, stop_rx) = watch::channel(false);
        let status_arc = Arc::clone(&self.status);
        let generation_arc = Arc::clone(&self.generation);
        let event_tx = self.event_tx.clone();
        let target_for_task = target.clone();
        let token_for_task = session_token.clone();
        let pin_for_task = active_pin.clone();
        let device_for_task = device_name.clone();
        let source_for_task = source_val.clone();
        let name_for_task = resolved_name.clone();

        let task = tokio::spawn(async move {
            run_send_loop(
                target_for_task,
                name_for_task,
                source_for_task,
                token_for_task,
                pin_for_task,
                device_for_task,
                capturer,
                stop_rx,
                status_arc,
                generation_arc,
                my_gen,
                event_tx,
            )
            .await;
        });

        *slot = Some(ActiveSender {
            target,
            auth_token: session_token,
            auth_pin: active_pin,
            device_name,
            stop_tx,
            task,
        });

        Ok(initial_status)
    }

    async fn stop_active_session(&self) {
        let active = {
            let mut slot = self.active.lock().await;
            slot.take()
        };

        if let Some(session) = active {
            let was_running = !session.task.is_finished();
            let _ = session.stop_tx.send(true);
            let mut handle = session.task;
            if timeout(Duration::from_millis(500), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ = handle.await;
            }

            if was_running {
                let mut headers: Vec<(&str, &str)> =
                    vec![("x-cast-device", session.device_name.as_str())];
                if let Some(ref tok) = session.auth_token {
                    headers.push(("x-cast-token", tok.as_str()));
                }
                if let Some(ref pin) = session.auth_pin {
                    headers.push(("x-cast-pin", pin.as_str()));
                }
                let _ = send_http(
                    &session.target,
                    Method::POST,
                    "/api/cast/disconnect",
                    &headers,
                    Vec::new(),
                    Duration::from_secs(2),
                )
                .await;
            }
        }
    }

    /// Aborts any active capture loop, sends best-effort `POST /api/cast/disconnect`, and emits
    /// the reset `CastSendStatus`.
    pub async fn stop(&self) -> CastSendStatus {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.stop_active_session().await;
        let reset = CastSendStatus::default();
        self.set_status_and_emit(reset)
    }
}

async fn post_pair(
    target: &ParsedCastTarget,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Result<(StatusCode, Vec<u8>), String> {
    let (status, resp) = send_http(
        target,
        Method::POST,
        "/api/cast/verify",
        headers,
        body.clone(),
        HTTP_REQUEST_TIMEOUT,
    )
    .await?;
    if status == StatusCode::NOT_FOUND {
        return send_http(
            target,
            Method::POST,
            "/api/cast/pair",
            headers,
            body,
            HTTP_REQUEST_TIMEOUT,
        )
        .await;
    }
    Ok((status, resp))
}

#[allow(clippy::too_many_arguments)]
async fn run_send_loop(
    target: ParsedCastTarget,
    target_name: String,
    source: String,
    auth_token: Option<String>,
    auth_pin: Option<String>,
    device_name: String,
    capturer: FrameCapturer,
    mut stop_rx: watch::Receiver<bool>,
    status_arc: Arc<Mutex<CastSendStatus>>,
    generation_arc: Arc<AtomicU64>,
    my_gen: u64,
    event_tx: broadcast::Sender<AppEvent>,
) {
    let (sse_stop_tx, mut sse_stop_rx) = watch::channel(false);
    let sse_target = target.clone();
    let sse_token = auth_token.clone();
    let sse_pin = auth_pin.clone();
    let sse_cancel = stop_rx.clone();
    let sse_task = tokio::spawn(async move {
        if listen_for_receiver_stop(sse_target, sse_token, sse_pin, sse_cancel).await {
            let _ = sse_stop_tx.send(true);
        }
    });

    let mut last_hash: Option<[u8; 32]> = None;
    let mut last_sent_at: Option<Instant> = None;
    let mut last_change_at = Instant::now();
    let mut frame_seq: u64 = 0;
    let mut consecutive_send_errors: u32 = 0;
    let mut final_error: Option<String> = None;
    let mut final_needs_pin = false;
    let mut remote_stopped = false;

    loop {
        if *stop_rx.borrow() || generation_arc.load(Ordering::SeqCst) != my_gen {
            break;
        }
        if *sse_stop_rx.borrow() {
            remote_stopped = true;
            break;
        }

        let cap = Arc::clone(&capturer);
        let captured = tokio::select! {
            _ = stop_rx.changed() => break,
            _ = sse_stop_rx.changed() => { remote_stopped = true; break; }
            res = cap() => res,
        };
        let jpeg_bytes = match captured {
            Ok(bytes) if !bytes.is_empty() => bytes,
            Err(err) => {
                final_error = Some(err);
                break;
            }
            Ok(_) => {
                // Empty capture: retry on next tick.
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    _ = sse_stop_rx.changed() => { remote_stopped = true; break; }
                    _ = tokio::time::sleep(IDLE_FRAME_INTERVAL) => continue,
                }
            }
        };

        let hash: [u8; 32] = Sha256::digest(&jpeg_bytes).into();
        let now = Instant::now();
        let changed = last_hash.is_none_or(|prev| prev != hash);
        let idle_due = last_sent_at.is_none_or(|t| now.saturating_duration_since(t) >= IDLE_FRAME_INTERVAL);

        if changed {
            last_change_at = now;
        }

        if changed || idle_due {
            let mut headers: Vec<(&str, &str)> = vec![
                ("content-type", "image/jpeg"),
                ("x-cast-device", device_name.as_str()),
            ];
            if let Some(ref tok) = auth_token {
                headers.push(("x-cast-token", tok.as_str()));
            }
            if let Some(ref pin) = auth_pin {
                headers.push(("x-cast-pin", pin.as_str()));
            }

            let post_res = tokio::select! {
                _ = stop_rx.changed() => break,
                _ = sse_stop_rx.changed() => { remote_stopped = true; break; }
                res = send_http(
                    &target,
                    Method::POST,
                    "/api/cast/frame",
                    &headers,
                    jpeg_bytes,
                    HTTP_REQUEST_TIMEOUT,
                ) => res,
            };

            match post_res {
                Ok((StatusCode::OK, _)) => {
                    if generation_arc.load(Ordering::SeqCst) != my_gen {
                        break;
                    }
                    consecutive_send_errors = 0;
                    last_hash = Some(hash);
                    last_sent_at = Some(Instant::now());
                    frame_seq = frame_seq.saturating_add(1);
                    let updated = CastSendStatus {
                        sending: true,
                        target_name: Some(target_name.clone()),
                        target_url: Some(target.base_url.clone()),
                        source: source.clone(),
                        frame_seq,
                        error: None,
                        needs_pin: false,
                    };
                    *status_arc.lock().unwrap_or_else(PoisonError::into_inner) = updated.clone();
                    if frame_seq == 1 || frame_seq.is_multiple_of(5) {
                        let _ = event_tx.send(AppEvent::CastSendStatus(updated));
                    }
                }
                Ok((StatusCode::UNAUTHORIZED, _)) => {
                    final_needs_pin = true;
                    final_error = Some("Receiver requires pairing PIN again.".to_string());
                    break;
                }
                Ok((code, _)) => {
                    tracing::debug!(status = %code, "cast sender frame rejected");
                }
                Err(err) => {
                    if *sse_stop_rx.borrow() {
                        remote_stopped = true;
                        break;
                    }
                    consecutive_send_errors = consecutive_send_errors.saturating_add(1);
                    tracing::warn!(
                        consecutive = consecutive_send_errors,
                        error = %err,
                        "cast sender transient frame upload error"
                    );
                    if consecutive_send_errors >= 3 {
                        final_error = Some(err);
                        break;
                    }
                }
            }
        }

        let wait = if Instant::now().saturating_duration_since(last_change_at) < ACTIVE_HOLD_DURATION
        {
            ACTIVE_FRAME_INTERVAL
        } else {
            IDLE_FRAME_INTERVAL
        };

        tokio::select! {
            _ = stop_rx.changed() => break,
            _ = sse_stop_rx.changed() => {
                remote_stopped = true;
                break;
            }
            _ = tokio::time::sleep(wait) => {}
        }
    }

    sse_task.abort();

    // If stopped remotely or via error (not manual stop() or superseded start()), update status.
    if !*stop_rx.borrow() && generation_arc.load(Ordering::SeqCst) == my_gen {
        let ended = CastSendStatus {
            sending: false,
            target_name: if final_needs_pin { Some(target_name) } else { None },
            target_url: if final_needs_pin { Some(target.base_url) } else { None },
            source,
            frame_seq: 0,
            error: if remote_stopped { None } else { final_error },
            needs_pin: final_needs_pin,
        };
        *status_arc.lock().unwrap_or_else(PoisonError::into_inner) = ended.clone();
        let _ = event_tx.send(AppEvent::CastSendStatus(ended));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::cast::CastReceiver;

    fn minimal_jpeg_with_tag(tag: u8) -> Vec<u8> {
        vec![
            0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x03, tag, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0,
            0x02, 0x80, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9,
        ]
    }

    #[test]
    fn parse_cast_target_handles_bare_host_port_http_https_and_embedded_pin() {
        let a = parse_cast_target("198.51.100.12:7788").expect("host:port");
        assert_eq!(a.host, "198.51.100.12");
        assert_eq!(a.port, 7788);
        assert!(!a.https);
        assert_eq!(a.base_url, "http://198.51.100.12:7788");
        assert_eq!(a.embedded_pin, None);

        let b = parse_cast_target("classroom-mac.local").expect("bare host");
        assert_eq!(b.host, "classroom-mac.local");
        assert_eq!(b.port, DEFAULT_CAST_PORT);
        assert_eq!(b.base_url, format!("http://classroom-mac.local:{DEFAULT_CAST_PORT}"));

        let c = parse_cast_target("https://127.0.0.1:49200/cast?pin=482910").expect("https with pin");
        assert!(c.https);
        assert_eq!(c.host, "127.0.0.1");
        assert_eq!(c.port, 49200);
        assert_eq!(c.base_url, "https://127.0.0.1:49200");
        assert_eq!(c.embedded_pin.as_deref(), Some("482910"));

        assert!(parse_cast_target("").is_err());
        assert!(parse_cast_target("127.0.0.1:0").is_err());
        assert!(parse_cast_target("ftp://127.0.0.1:7788").is_err());
        assert_eq!(format_host_port("::1", 7788), "[::1]:7788");
    }

    #[test]
    fn sse_buffer_trim_handles_multibyte_utf8_and_dnssd_rmv_removes_added_peer() {
        // Build a >8192 byte buffer where a 4-byte emoji straddles `len - 1024`.
        let mut buf = "a".repeat(7170);
        buf.push('🎓'); // 4 bytes: indices 7170..7174; total len = 7174 + 1022 = 8196 -> len - 1024 = 7172 (mid-emoji!)
        buf.push_str(&"b".repeat(1022));
        assert!(!buf.is_char_boundary(buf.len() - 1024));
        trim_sse_buffer_utf8_safe(&mut buf);
        assert!(buf.len() <= 1024 && buf.ends_with("bbb"));

        let browse = "\
 9:30:00.100  Add        2   6 local.               _didactum-cast._tcp. Ephemeral Mac
 9:30:00.120  Add        2   6 local.               _didactum-cast._tcp. Staying Mac
 9:30:00.140  Rmv        0   6 local.               _didactum-cast._tcp. Ephemeral Mac
";
        assert_eq!(parse_dnssd_browse_output(browse, DIDACTUM_SERVICE), vec!["Staying Mac"]);
    }

    #[tokio::test]
    async fn pair_500_fails_closed_and_concurrent_stop_cancels_inflight_start() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}");
        let (slow_gate_tx, slow_gate_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let mut gate = Some(slow_gate_rx);
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /api/cast/info") {
                    if let Some(rx) = gate.take() {
                        // First /info succeeds immediately (for the 500 pair test).
                        let body = r#"{"running":true,"displayName":"Faulty Mac","requiresPin":true}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        drop(rx);
                    } else {
                        // Second /info waits briefly so stop() overtakes start() mid-flight.
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        let body = r#"{"running":true,"displayName":"Slow Mac","requiresPin":false}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                } else {
                    let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom";
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });
        let _ = slow_gate_tx.send(());

        let (tx_ev, _tx_rx) = broadcast::channel(32);
        let sender = Arc::new(CastSender::new(tx_ev));
        let captures = Arc::new(AtomicUsize::new(0));
        let cap_count = Arc::clone(&captures);
        let capturer: FrameCapturer = Arc::new(move || {
            cap_count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(minimal_jpeg_with_tag(1)) })
        });

        // 1. Non-401 error (500) during no-PIN verify must fail closed and never start sending.
        let err = sender
            .start_with_capturer(&url, None, None, None, Arc::clone(&capturer))
            .await;
        assert!(err.is_err(), "HTTP 500 during no-PIN verify must fail closed");
        assert!(!sender.status().sending, "failed pairing must not enter sending state");
        assert_eq!(captures.load(Ordering::SeqCst), 0);

        // 2. Concurrent stop() while start() is awaiting /api/cast/info prevents orphaned send loop.
        let s1 = Arc::clone(&sender);
        let u1 = url.clone();
        let c1 = Arc::clone(&capturer);
        let start_fut = tokio::spawn(async move { s1.start_with_capturer(&u1, None, None, None, c1).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let stopped = sender.stop().await;
        assert!(!stopped.sending);
        let _ = start_fut.await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!sender.status().sending, "superseded start() must not start sending after stop()");
        assert_eq!(captures.load(Ordering::SeqCst), 0, "superseded start() must not leak capture loop");

        server.abort();
    }

    #[test]
    fn dnssd_browse_and_lookup_parsers_extract_peers_and_exclude_self() {
        let browse = "\
Browsing for _didactum-cast._tcp.local
DATE: ---Mon 06 Dec 2026---
 9:30:00.000  ...STARTING...
Timestamp     A/R    Flags  if Domain               Service Type         Instance Name
 9:30:00.100  Add        2   6 local.               _didactum-cast._tcp. Didactum Sephira
 9:30:00.120  Add        2   6 local.               _didactum-cast._tcp. Didactum Teacher Mac
 9:30:00.140  Rmv        0   6 local.               _didactum-cast._tcp. Didactum Old
";
        let instances = parse_dnssd_browse_output(browse, DIDACTUM_SERVICE);
        assert_eq!(instances, vec!["Didactum Sephira", "Didactum Teacher Mac"]);

        let lookup = "\
Lookup Didactum Sephira._didactum-cast._tcp.local
 9:30:01.000  Didactum\\032Sephira._didactum-cast._tcp.local. can be reached at sephira-mac.local.:7788 (interface 6)
 path=/cast version=1
";
        assert_eq!(
            parse_dnssd_lookup_details(lookup),
            vec![endpoint("sephira-mac.local", 7788, None)]
        );

        assert!(is_self_receiver(
            "sephira-mac.local",
            7788,
            Some(7788),
            Some("198.51.100.5"),
            Some("sephira-mac.local"),
        ));
        assert!(!is_self_receiver(
            "teacher-mac.local",
            7788,
            Some(7788),
            Some("198.51.100.5"),
            Some("sephira-mac.local"),
        ));
    }

    #[tokio::test]
    async fn sender_pairs_with_pin_streams_to_receiver_and_stops_on_receiver_sse_stop() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-cast-sender-e2e-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let (rx_tx, _rx_ev) = broadcast::channel(64);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("snaps"),
            dir.join("tls"),
            rx_tx,
        ));
        receiver.set_display_name("Didactum Lab").await;
        let rx_status = receiver.start(Some(0)).await.expect("start receiver");
        let port = rx_status.port.expect("port");
        let pin = rx_status.pin.clone().expect("pin");
        let url = format!("http://127.0.0.1:{port}");

        // Probe peer discovers friendly displayName.
        let peer = probe_cast_peer("127.0.0.1", port, "fallback")
            .await
            .expect("probe peer");
        assert_eq!(peer.name, "Didactum Lab");
        assert_eq!(peer.port, port);

        // HTTPS LAN transport via shared OutboundClient::shared_lan() completes TLS on same port.
        let https_target = parse_cast_target(&format!("https://127.0.0.1:{port}")).expect("https target");
        let (https_status, https_body) =
            send_http(&https_target, Method::GET, "/api/cast/info", &[], Vec::new(), PROBE_TIMEOUT)
                .await
                .expect("HTTPS LAN info");
        assert_eq!(https_status, StatusCode::OK);
        let https_info: Value = serde_json::from_slice(&https_body).expect("https info json");
        assert_eq!(https_info["displayName"], "Didactum Lab");

        let (tx_ev, _tx_rx) = broadcast::channel(64);
        let sender = CastSender::new(tx_ev);
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_cb = Arc::clone(&counter);
        let capturer: FrameCapturer = Arc::new(move || {
            let n = counter_cb.fetch_add(1, Ordering::SeqCst) as u8;
            Box::pin(async move { Ok(minimal_jpeg_with_tag(n)) })
        });

        // 1. Calling start without PIN returns clean needsPin: true (not sending).
        let needs_pin = sender
            .start_with_capturer(&url, None, None, None, Arc::clone(&capturer))
            .await
            .expect("start without pin returns status");
        assert!(!needs_pin.sending);
        assert!(needs_pin.needs_pin);
        assert_eq!(needs_pin.target_name.as_deref(), Some("Didactum Lab"));

        // 2. Starting with valid PIN connects, caches trust token, and streams frames.
        let started = sender
            .start_with_capturer(&url, None, Some(pin.clone()), None, Arc::clone(&capturer))
            .await
            .expect("start with pin");
        assert!(started.sending);
        assert!(!started.needs_pin);

        for _ in 0..40 {
            if receiver.status().frame_seq >= 1 && sender.status().frame_seq >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(receiver.status().frame_seq >= 1, "receiver must receive frames from sender");
        assert!(sender.status().frame_seq >= 1, "sender must track frame_seq");

        // 3. Stopping on the sender disconnects the receiver cleanly!
        let stopped_sender = sender.stop().await;
        assert!(!stopped_sender.sending);
        for _ in 0..30 {
            if receiver.status().connected_device.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            receiver.status().connected_device,
            None,
            "sender stop must disconnect receiver"
        );

        // 4. Reconnecting WITHOUT re-entering PIN succeeds via cached trust token!
        let resumed = sender
            .start_with_capturer(&url, None, None, None, Arc::clone(&capturer))
            .await
            .expect("reconnect via trust token");
        assert!(resumed.sending, "cached trust token must reconnect without PIN");
        assert!(!resumed.needs_pin);

        for _ in 0..40 {
            if receiver.status().frame_seq >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // 5. Stopping on the RECEIVER broadcasts SSE `event: stop` which stops the SENDER automatically!
        receiver.stop().await;
        for _ in 0..60 {
            if !sender.status().sending {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !sender.status().sending,
            "stopping receiver must stop sender via SSE stop event"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sort_connect_addrs_prefers_ipv4_then_non_link_local_v6_then_link_local_v6() {
        let ll_v6: SocketAddr = "[fe80::185d:c4e6:c74a:77c9]:7788".parse().unwrap();
        let ula_v6: SocketAddr = "[fd4d:1754:f2b3:4d06::1]:7788".parse().unwrap();
        let v4 = SocketAddr::from((Ipv4Addr::new(192, 168, 1, 42), 7788));
        let sorted = sort_connect_addrs(vec![ll_v6, ula_v6, v4, v4, ll_v6]);
        assert_eq!(sorted, vec![v4, ula_v6, ll_v6]);
    }

    #[test]
    fn dnssd_lookup_details_extracts_optional_txt_ipv4_and_keeps_compat() {
        let sample_ip = Ipv4Addr::new(192, 168, 1, 42).to_string();
        let with_ip = format!(
            "Lookup Didactum._didactum-cast._tcp.local\n\
             14:23:23.781  Didactum._didactum-cast._tcp.local. can be reached at study-host.local.:7788 (interface 7) Flags: 1\n \
             path=/cast version=1 ip={sample_ip}\n"
        );
        assert_eq!(
            parse_dnssd_lookup_details(&with_ip),
            vec![endpoint("study-host.local", 7788, Some(sample_ip))]
        );

        let without_ip = "\
14:23:25.862  Didactum\\032Learner._didactum-cast._tcp.local. can be reached at learner-mac.local.:7788 (interface 7) Flags: 1
 path=/cast version=1
";
        assert_eq!(
            parse_dnssd_lookup_details(without_ip),
            vec![endpoint("learner-mac.local", 7788, None)]
        );
    }

    fn endpoint(host: &str, port: u16, txt_ip: Option<String>) -> DnssdEndpoint {
        DnssdEndpoint {
            host: host.to_string(),
            port,
            txt_ip,
            screen_mirroring: None,
        }
    }

    #[test]
    fn dnssd_lookup_keeps_every_host_an_instance_answers_on() {
        let first = Ipv4Addr::new(192, 168, 1, 42).to_string();
        let second = Ipv4Addr::new(192, 168, 1, 43).to_string();
        let lookup = format!(
            "Lookup Didactum._didactum-cast._tcp.local\n\
             9:30:01.000  Didactum._didactum-cast._tcp.local. can be reached at room-a.local.:7788 (interface 15) Flags: 1\n \
             path=/cast version=1 ip={first}\n\
             9:30:01.000  Didactum._didactum-cast._tcp.local. can be reached at room-a.local.:7788 (interface 7) Flags: 1\n \
             path=/cast version=1 ip={first}\n\
             9:30:01.001  Didactum._didactum-cast._tcp.local. can be reached at room-b.local.:7790 (interface 7)\n \
             path=/cast version=1 ip={second}\n"
        );
        assert_eq!(
            parse_dnssd_lookup_details(&lookup),
            vec![
                endpoint("room-a.local", 7788, Some(first)),
                endpoint("room-b.local", 7790, Some(second)),
            ]
        );
    }

    /// A LAN made of `dns-sd` output in the shape macOS prints, where `room-mac.local` runs
    /// Didactum and `failure` is what connecting to it returns.
    fn scripted_lan(failure: Option<String>) -> Lan {
        let dnssd = |args: Vec<String>, _: Duration| -> LanFuture<String> {
            let add = |service: &str, name: &str| {
                format!("16:51:27.841  Add        3  15 local.               {service}.       {name}\n")
            };
            let at = |host: &str, port: u16, txt: &str| {
                format!("16:51:40.457  x can be reached at {host}.:{port} (interface 15) Flags: 1\n {txt}\n")
            };
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = match args.as_slice() {
                ["-B", DIDACTUM_SERVICE, _] => add(DIDACTUM_SERVICE, "Didactum (Room Mac)"),
                ["-B", AIRPLAY_SERVICE, _] => [
                    "Living Room",
                    "Hall Soundbar",
                    "Didactum (Room Mac)",
                    "Didactum (This Mac)",
                    "This Mac",
                ]
                .map(|name| add(AIRPLAY_SERVICE, name))
                .concat(),
                ["-L", "Didactum (Room Mac)", DIDACTUM_SERVICE, _] => {
                    at("room-mac.local", 7788, "path=/cast version=1")
                }
                ["-L", "Living Room", ..] => at(
                    "Living-Room.local",
                    7000,
                    "features=0x4A7FDFD5,0x3C177FDE model=AppleTV14,1",
                ),
                ["-L", "Hall Soundbar", ..] => at(
                    "hall-soundbar.local",
                    7000,
                    r"features=0x445F8A00,0x1C340 model=Hall\ Soundbar",
                ),
                _ => String::new(),
            };
            Box::pin(async move { out })
        };
        Lan {
            dnssd: Box::new(dnssd),
            probe: Arc::new(move |host, port, name| {
                let result = match &failure {
                    Some(err) => Err(err.clone()),
                    None => Ok(CastPeer {
                        name,
                        url: format!("http://{host}:{port}"),
                        host,
                        port,
                        https: false,
                    }),
                };
                Box::pin(async move { result })
            }),
            send_blocked: Box::new(|| Box::pin(async { false })),
        }
    }

    fn this_mac() -> ThisMac {
        ThisMac {
            names: vec!["Didactum (This Mac)".into(), "This Mac".into()],
            ..ThisMac::default()
        }
    }

    #[tokio::test]
    async fn discovery_lists_airplay_displays_apart_from_speakers_didactum_and_this_mac() {
        let found = discover_with(scripted_lan(None), this_mac()).await;
        let peers: Vec<&str> = found.peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(peers, ["Didactum (Room Mac)"]);
        assert_eq!(
            found.airplay_displays,
            vec![AirPlayDisplay {
                name: "Living Room".into(),
                host: "Living-Room.local".into(),
            }]
        );
        assert!(!found.local_network_blocked);
        assert_eq!(found.diagnostic, None);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn discovery_reports_a_local_network_block_instead_of_dropping_the_peer() {
        let lan_ip = Ipv4Addr::new(192, 168, 1, 42).to_string();
        let unreachable = std::io::Error::from_raw_os_error(65);
        let failure = format_lan_connect_error(&lan_ip, &format!("{lan_ip}:7788"), &unreachable);

        let found = discover_with(scripted_lan(Some(failure)), this_mac()).await;
        assert!(found.peers.is_empty());
        assert!(found.local_network_blocked);
        assert_eq!(found.diagnostic.as_deref(), Some(LOCAL_NETWORK_PERMISSION_MSG));
        let wire = serde_json::to_value(&found).expect("wire");
        assert_eq!(wire["localNetworkBlocked"], true);
        assert_eq!(wire["airplayDisplays"][0]["name"], "Living Room");

        // Any other failure is not a permission problem.
        let refused = discover_with(scripted_lan(Some("Connection refused".into())), this_mac()).await;
        assert!(!refused.local_network_blocked);
    }

    #[test]
    fn lan_connect_error_explains_macos_local_network_block_on_ehostunreach() {
        let lan_ip = Ipv4Addr::new(192, 168, 1, 42).to_string();
        let lan_addr = format!("{lan_ip}:7788");
        #[cfg(target_os = "macos")]
        {
            let err = std::io::Error::from_raw_os_error(65);
            let msg = format_lan_connect_error(&lan_ip, &lan_addr, &err);
            assert!(msg.contains("Local Network"), "expected Local Network guidance, got: {msg}");

            let non_lan = format_lan_connect_error("example.com", "example.com:7788", &err);
            assert!(!non_lan.contains("Local Network"), "non-LAN error must not claim Local Network block");
        }
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied");
        let msg = format_lan_connect_error(&lan_ip, &lan_addr, &denied);
        assert!(msg.contains("Local Network"), "expected Local Network guidance, got: {msg}");
    }
}
