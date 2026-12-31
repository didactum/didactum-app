//! Auto-discovery of an already-running model server or cluster router.
//!
//! Checks explicit environment variables first, then probes well-known loopback
//! ports so Didactum uses a server that is already there instead of prompting the
//! user to download weights again.

use std::path::Path;
use std::time::Duration;

use http::Method;
use serde_json::Value;
use tokio::task::JoinSet;
use tokio::time::{timeout_at, Instant};

use crate::engine::EngineKind;
use crate::http::Server;

const PROBE_TIMEOUT: Duration = Duration::from_millis(600);

/// An already-running model server discovered in the host environment.
#[derive(Clone, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub base_url: String,
    /// The key the server accepted, or the first candidate when it accepted none.
    pub api_key: Option<String>,
    pub source: String,
    /// Server version reported by `/health`, when available.
    pub version: Option<String>,
    /// Which engine its `/health` answer says it is, when it says.
    pub engine: Option<EngineKind>,
}

impl std::fmt::Debug for DiscoveredServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoveredServer")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("source", &self.source)
            .field("version", &self.version)
            .field("engine", &self.engine)
            .finish()
    }
}

/// One candidate endpoint to probe during discovery.
#[derive(Clone)]
pub struct DiscoveryCandidate {
    pub base_url: String,
    /// Keys to try against `/v1/models`, in order. No key at all is always tried last.
    pub api_keys: Vec<String>,
    pub source: String,
}

impl std::fmt::Debug for DiscoveryCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoveryCandidate")
            .field("base_url", &self.base_url)
            .field("api_keys", &self.api_keys.len())
            .field("source", &self.source)
            .finish()
    }
}

/// Whether `DIDACTUM_DISABLE_AUTODISCOVER` disables loopback port probing.
pub(crate) fn autodiscover_disabled() -> bool {
    std::env::var(protocol::brand_env!("DISABLE_AUTODISCOVER"))
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

/// Discover an already-running model server from environment variables or
/// well-known loopback ports (`8094` router, `8000` common server default, `8092` replica, `18420` Didactum Engine).
///
/// Set `DIDACTUM_DISABLE_AUTODISCOVER=1` to skip loopback probing (useful in hermetic tests).
pub async fn discover_external_server() -> Option<DiscoveredServer> {
    if let Some(configured) = env_configured_server() {
        return Some(configured);
    }
    if autodiscover_disabled() {
        return None;
    }

    let api_keys = local_api_keys();
    let candidate = |port: u16, what: &str| DiscoveryCandidate {
        base_url: format!("http://127.0.0.1:{port}"),
        api_keys: api_keys.clone(),
        source: format!("{what} (127.0.0.1:{port})"),
    };
    let mut candidates = vec![
        candidate(8094, "local model router"),
        candidate(8000, "running local server"),
        candidate(8092, "running local server"),
        candidate(18420, "running local server"),
    ];
    // Preserve order and avoid duplicate URLs.
    candidates.dedup_by(|a, b| a.base_url == b.base_url);

    probe_candidates(&candidates).await
}

/// Which local inference engine answered a probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalEngineKind {
    Ollama,
    LmStudio,
    /// llama.cpp `llama-server` or MLX-LM (`mlx_lm.server`): both default to 8080.
    LlamaCpp,
}

impl LocalEngineKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::LmStudio => "LM Studio",
            Self::LlamaCpp => "llama.cpp / MLX-LM",
        }
    }
}

/// Another OpenAI-compatible server found on this Mac, with the models it serves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalEngine {
    pub kind: LocalEngineKind,
    pub base_url: String,
    pub models: Vec<String>,
}

/// Loopback ports of the engines Didactum can use besides its own.
pub const LOCAL_ENGINE_PORTS: [(LocalEngineKind, u16); 3] = [
    (LocalEngineKind::Ollama, 11434),
    (LocalEngineKind::LmStudio, 1234),
    (LocalEngineKind::LlamaCpp, 8080),
];

/// Model ids from an OpenAI `/v1/models` list, or `None` when the body is not one.
pub fn parse_openai_model_ids(body: &Value) -> Option<Vec<String>> {
    let data = body.get("data")?.as_array()?;
    if !is_openai_models_list(body) {
        return None;
    }
    Some(
        data.iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect(),
    )
}

/// Ask `base_url` for `/v1/models`. `Some(ids)` only when it answers like an OpenAI server.
pub async fn probe_openai_models(base_url: &str, api_key: Option<&str>) -> Option<Vec<String>> {
    let server = Server {
        base_url: normalize_base_url(base_url),
        api_key: api_key.map(str::to_string).filter(|k| !k.is_empty()),
    };
    match server
        .call_within(Method::GET, "/v1/models", None, PROBE_TIMEOUT)
        .await
    {
        Ok((200, body)) => parse_openai_model_ids(&body),
        _ => None,
    }
}

/// Probe loopback `ports` for Ollama, LM Studio and llama.cpp / MLX-LM servers.
pub async fn probe_local_engines(ports: &[(LocalEngineKind, u16)]) -> Vec<LocalEngine> {
    let mut found = Vec::new();
    for &(kind, port) in ports {
        let base_url = format!("http://127.0.0.1:{port}");
        if let Some(models) = probe_openai_models(&base_url, None).await {
            found.push(LocalEngine { kind, base_url, models });
        }
    }
    found
}

/// Running Ollama / LM Studio / llama.cpp / MLX-LM servers on this Mac.
/// Honors `DIDACTUM_DISABLE_AUTODISCOVER=1`.
pub async fn discover_local_engines() -> Vec<LocalEngine> {
    if autodiscover_disabled() {
        return Vec::new();
    }
    probe_local_engines(&LOCAL_ENGINE_PORTS).await
}

/// Whether `url` points at this machine. Strict Offline Mode allows nothing else.
pub fn is_loopback_url(url: &str) -> bool {
    let rest = url.trim().split("://").nth(1).unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Probe every candidate at once under one [`PROBE_TIMEOUT`], returning the first in
/// priority (list) order that proves itself to be an OpenAI-compatible model server.
pub async fn probe_candidates(candidates: &[DiscoveryCandidate]) -> Option<DiscoveredServer> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut probes = JoinSet::new();
    for (rank, candidate) in candidates.iter().cloned().enumerate() {
        probes.spawn(async move { (rank, probe_candidate(candidate, deadline).await) });
    }
    // `None` while a probe is still running.
    let mut outcomes: Vec<Option<Option<DiscoveredServer>>> = vec![None; candidates.len()];
    let mut next = 0;
    while let Some(joined) = probes.join_next().await {
        let Ok((rank, outcome)) = joined else {
            continue;
        };
        outcomes[rank] = Some(outcome);
        // Answer as soon as every higher-priority candidate has been ruled out.
        while let Some(Some(outcome)) = outcomes.get(next) {
            if let Some(found) = outcome {
                return Some(found.clone());
            }
            next += 1;
        }
    }
    None
}

async fn probe_candidate(
    candidate: DiscoveryCandidate,
    deadline: Instant,
) -> Option<DiscoveredServer> {
    let base_url = normalize_base_url(&candidate.base_url);
    if base_url.is_empty() {
        return None;
    }
    let server = Server {
        base_url: base_url.clone(),
        api_key: candidate.api_keys.first().cloned(),
    };
    let (version, engine) = timeout_at(deadline, probe_model_endpoint(&server))
        .await
        .ok()
        .flatten()?;
    // A server already recognized is kept even if checking its keys runs out of time.
    let api_key = timeout_at(deadline, accepted_api_key(&base_url, &candidate.api_keys))
        .await
        .unwrap_or_else(|_| candidate.api_keys.first().cloned());
    Some(DiscoveredServer {
        base_url,
        api_key,
        source: candidate.source,
        version,
        engine,
    })
}

/// The first of `keys` (then no key at all) that `/v1/models` does not refuse.
///
/// A server that refuses every key is still returned by discovery, with the first key, so
/// the supervisor reports the rejection (`Auth401`) instead of pretending nothing is there.
async fn accepted_api_key(base_url: &str, keys: &[String]) -> Option<String> {
    let tries = keys.iter().cloned().map(Some).chain(std::iter::once(None));
    for key in tries {
        let server = Server {
            base_url: base_url.to_string(),
            api_key: key.clone(),
        };
        match server
            .call_within(Method::GET, "/v1/models", None, PROBE_TIMEOUT)
            .await
        {
            Ok((401 | 403, _)) => continue,
            // Accepted, or a server that does not guard `/v1/models`: auth is not the issue.
            _ => return key,
        }
    }
    keys.first().cloned()
}

/// Keys a model server on this Mac may expect, most explicit first: the environment, then what
/// an installed server app saved in its settings, then its shared key file.
pub fn local_api_keys() -> Vec<String> {
    let mut keys: Vec<String> = read_env_api_key().into_iter().collect();
    if let Some(home) = dirs::home_dir() {
        keys.extend(api_keys_in_home(&home));
    }
    dedup_keys(keys)
}

/// Keys found under `home`: `auth.api_key` (or a top-level `api_key`) in the `settings.json` of
/// oMLX, a third-party server Didactum can connect to, then its `~/.omlx/lan.key`.
pub fn api_keys_in_home(home: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    for settings in [
        home.join(".omlx/settings.json"),
        home.join("Library/Application Support/oMLX/settings.json"),
    ] {
        keys.extend(read_settings_key(&settings));
    }
    keys.extend(read_key_file(&home.join(".omlx/lan.key")));
    dedup_keys(keys)
}

fn read_settings_key(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let settings: Value = serde_json::from_slice(&bytes).ok()?;
    let key = [&settings["auth"]["api_key"], &settings["api_key"]]
        .into_iter()
        .find_map(|v| v.as_str().map(str::trim).filter(|k| !k.is_empty()))
        .map(str::to_string);
    key
}

fn read_key_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn dedup_keys(keys: Vec<String>) -> Vec<String> {
    let mut seen = Vec::with_capacity(keys.len());
    for key in keys {
        if !seen.contains(&key) {
            seen.push(key);
        }
    }
    seen
}

/// Variables that name a server, most explicit first, each with how its source is described.
/// `DIDACTUM_OMLX_URL` is what Didactum called its own through 1.6.0; the last two are the
/// third-party oMLX server's.
pub const SERVER_URL_VARS: [(&str, &str); 4] = [
    (protocol::brand_env!("LOCAL_ENGINE_URL"), "configured endpoint"),
    (protocol::brand_env!("OMLX_URL"), "configured endpoint"),
    ("OMLX_BASE_URL", "environment (OMLX_BASE_URL)"),
    ("OMLX_URL", "environment (OMLX_URL)"),
];
/// Variables that hold that server's key, named as in [`SERVER_URL_VARS`].
pub const SERVER_KEY_VARS: [&str; 3] =
    [protocol::brand_env!("LOCAL_ENGINE_API_KEY"), protocol::brand_env!("OMLX_API_KEY"), "OMLX_API_KEY"];

/// Check the explicit environment overrides in [`SERVER_URL_VARS`].
pub fn env_configured_server() -> Option<DiscoveredServer> {
    let api_key = read_env_api_key();
    for (var, source) in SERVER_URL_VARS {
        if let Ok(raw) = std::env::var(var) {
            let base_url = normalize_base_url(&raw);
            if !base_url.is_empty() {
                return Some(DiscoveredServer {
                    base_url,
                    api_key,
                    source: source.to_string(),
                    version: None,
                    engine: None,
                });
            }
        }
    }
    None
}

fn read_env_api_key() -> Option<String> {
    for var in SERVER_KEY_VARS {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/v1")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

/// Verify that an HTTP server on a candidate port actually speaks the
/// OpenAI models protocol (prevents false positives on unrelated local dev servers).
/// When recognized, returns the `/health` version string and engine, if it gives them.
async fn probe_model_endpoint(server: &Server) -> Option<(Option<String>, Option<EngineKind>)> {
    let mut checked_openai_models = false;
    // 1. Check `/health` first (fast and exposes `engine_pool` / `default_model` / `loading` / `version`).
    if let Ok((status, body)) = server
        .call_within(Method::GET, "/health", None, PROBE_TIMEOUT)
        .await
    {
        let version = body
            .get("version")
            .and_then(Value::as_str)
            .and_then(protocol::version::extract_semver);
        let engine = server_engine(&body);
        if is_server_health(status, &body) {
            return Some((version, engine));
        }
        // A generic `{ "status": "ok" }` might be another service; confirm via `/v1/models`.
        if status == 200 {
            checked_openai_models = true;
            if let Ok((200, models)) = server
                .call_within(Method::GET, "/v1/models", None, PROBE_TIMEOUT)
                .await
            {
                if is_openai_models_list(&models) {
                    return Some((version, engine));
                }
            }
        }
    }

    // 2. Fall back to `/v1/models/status` or `/v1/models` directly.
    if let Ok((200, body)) = server
        .call_within(Method::GET, "/v1/models/status", None, PROBE_TIMEOUT)
        .await
    {
        if body.get("models").and_then(Value::as_array).is_some() {
            return Some((None, None));
        }
    }
    if !checked_openai_models {
        if let Ok((200, body)) = server
            .call_within(Method::GET, "/v1/models", None, PROBE_TIMEOUT)
            .await
        {
            if is_openai_models_list(&body) {
                return Some((None, None));
            }
        }
    }

    None
}

/// `dade` names the `loaded_model` in its `/health` answer.
pub(crate) fn server_engine(body: &Value) -> Option<EngineKind> {
    body.get("loaded_model").map(|_| EngineKind::Dade)
}

fn is_server_health(status: u16, body: &Value) -> bool {
    if status == 503 && body.get("status").and_then(Value::as_str) == Some("loading") {
        return true;
    }
    if status != 200 {
        return false;
    }
    body.get("engine_pool").is_some()
        || body.get("default_model").and_then(Value::as_str).is_some()
        || body.get("status").and_then(Value::as_str) == Some("healthy")
}

fn is_openai_models_list(body: &Value) -> bool {
    body.get("data").and_then(Value::as_array).is_some()
        && (body.get("object").and_then(Value::as_str) == Some("list")
            || body
                .get("data")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|m| m.get("id").and_then(Value::as_str).is_some())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_one_shot_http(routes: Vec<(&'static str, u16, &'static str)>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (code, body) = routes
                    .iter()
                    .find(|(p, _, _)| *p == path)
                    .map(|(_, c, b)| (*c, *b))
                    .unwrap_or((404, "{}"));
                let resp = format!(
                    "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn discovers_model_server_and_skips_unrelated_http_servers() {
        let random_port = spawn_one_shot_http(vec![
            ("/health", 200, r#"{"status":"ok","app":"unrelated"}"#),
            ("/v1/models", 404, r#"{"error":"nope"}"#),
            ("/v1/models/status", 404, r#"{"error":"nope"}"#),
        ])
        .await;

        let server_port = spawn_one_shot_http(vec![(
            "/health",
            200,
            r#"{"status":"healthy","default_model":"Inkling-2-Mini-oQ4e-mtp","engine_pool":{"loaded_count":1}}"#,
        )])
        .await;

        let found = probe_candidates(&[
            DiscoveryCandidate {
                base_url: format!("http://127.0.0.1:{random_port}"),
                api_keys: Vec::new(),
                source: "unrelated".to_string(),
            },
            DiscoveryCandidate {
                base_url: format!("http://127.0.0.1:{server_port}"),
                api_keys: Vec::new(),
                source: "local model router".to_string(),
            },
        ])
        .await
        .expect("must discover the model server");

        assert_eq!(found.base_url, format!("http://127.0.0.1:{server_port}"));
        assert_eq!(found.source, "local model router");
    }

    #[tokio::test]
    async fn discovers_503_loading_skips_stalled_and_enforces_bearer_auth_fallback() {
        // 1. Stalled server accepts TCP and holds connections open past PROBE_TIMEOUT.
        let stalled_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled_port = stalled_listener.local_addr().unwrap().port();
        let (_hold_tx, mut hold_rx) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                tokio::select! {
                    Ok((stream, _)) = stalled_listener.accept() => held.push(stream),
                    _ = hold_rx.changed() => break,
                }
            }
        });

        // 2. Auth-gated server: /health returns 401, /v1/models/status requires Bearer key.
        let auth_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let auth_port = auth_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut stream, _)) = auth_listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let authed = req
                    .to_ascii_lowercase()
                    .contains("authorization: bearer good-key");
                let (code, body) = match (path, authed) {
                    ("/v1/models/status", true) => (200, r#"{"models":[{"id":"gemma-4-12B-it-MLX-4bit"}]}"#),
                    (_, false) => (401, r#"{"error":"unauthorized"}"#),
                    _ => (404, "{}"),
                };
                let resp = format!(
                    "HTTP/1.1 {code} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        // Stalled server is skipped; wrong-key auth server is skipped; right-key auth server matches.
        let found = probe_candidates(&[
            DiscoveryCandidate {
                base_url: format!("http://127.0.0.1:{stalled_port}"),
                api_keys: Vec::new(),
                source: "stalled".to_string(),
            },
            DiscoveryCandidate {
                base_url: format!("http://127.0.0.1:{auth_port}"),
                api_keys: vec!["wrong-key".to_string()],
                source: "bad-auth".to_string(),
            },
            DiscoveryCandidate {
                base_url: format!("http://127.0.0.1:{auth_port}"),
                api_keys: vec!["good-key".to_string()],
                source: "good-auth".to_string(),
            },
        ])
        .await
        .expect("must skip stalled and bad-auth to discover good-auth");
        assert_eq!(found.source, "good-auth");
        assert_eq!(found.api_key.as_deref(), Some("good-key"));

        // 3. Cold-boot 503 {"status":"loading"} is recognized immediately as a model server,
        //    and generic /health {"status":"ok"} falls back to /v1/models OpenAI list.
        let loading_port =
            spawn_one_shot_http(vec![("/health", 503, r#"{"status":"loading"}"#)]).await;
        let loading = probe_candidates(&[DiscoveryCandidate {
            base_url: format!("http://127.0.0.1:{loading_port}/v1/"),
            api_keys: Vec::new(),
            source: "cold-boot-loading".to_string(),
        }])
        .await
        .expect("503 loading must count as a model server");
        assert_eq!(loading.base_url, format!("http://127.0.0.1:{loading_port}"));

        let openai_port = spawn_one_shot_http(vec![
            ("/health", 200, r#"{"status":"ok"}"#),
            ("/v1/models", 200, r#"{"object":"list","data":[{"id":"lmstudio-community/gemma-4-12B-it-MLX-4bit"}]}"#),
        ])
        .await;
        let fallback = probe_candidates(&[DiscoveryCandidate {
            base_url: format!("http://127.0.0.1:{openai_port}"),
            api_keys: Vec::new(),
            source: "openai-fallback".to_string(),
        }])
        .await
        .expect("generic ok + OpenAI /v1/models list must match");
        assert_eq!(fallback.source, "openai-fallback");
    }

    #[tokio::test]
    async fn discovers_fake_ollama_and_lm_studio_on_loopback_and_skips_non_openai() {
        let models = r#"{"object":"list","data":[{"id":"llama3.2:3b"},{"id":"qwen3:8b"}]}"#;
        let ollama = spawn_one_shot_http(vec![("/v1/models", 200, models)]).await;
        let lms = spawn_one_shot_http(vec![(
            "/v1/models",
            200,
            r#"{"object":"list","data":[{"id":"gemma-4-12b"}]}"#,
        )])
        .await;
        let other = spawn_one_shot_http(vec![("/v1/models", 200, r#"{"hello":"world"}"#)]).await;
        let found = probe_local_engines(&[
            (LocalEngineKind::Ollama, ollama),
            (LocalEngineKind::LmStudio, lms),
            (LocalEngineKind::LlamaCpp, other),
        ])
        .await;
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].kind, LocalEngineKind::Ollama);
        assert_eq!(found[0].models, ["llama3.2:3b", "qwen3:8b"]);
        assert_eq!(found[1].kind, LocalEngineKind::LmStudio);
        assert_eq!(found[1].base_url, format!("http://127.0.0.1:{lms}"));
    }

    #[test]
    fn loopback_check_blocks_lan_hosts_and_userinfo_tricks() {
        for ok in ["http://127.0.0.1:11434", "http://localhost:1234/v1", "http://[::1]:8080", "http://127.5.5.5"] {
            assert!(is_loopback_url(ok), "{ok}");
        }
        for bad in [
            "http://192.0.2.20:1234",
            "https://llm.example.com/v1",
            "http://localhost@evil.example:80",
            "http://127.0.0.1.evil.example",
            "not a url",
        ] {
            assert!(!is_loopback_url(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn stalled_ports_share_one_timeout_window_and_keep_priority() {
        let mut held = Vec::new();
        let mut candidates = Vec::new();
        for rank in 0..3 {
            // Bound but never accepted: the connection opens and nothing answers.
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            held.push(listener);
            candidates.push(DiscoveryCandidate {
                base_url: format!("http://127.0.0.1:{port}"),
                api_keys: Vec::new(),
                source: format!("stalled {rank}"),
            });
        }
        let port = spawn_one_shot_http(vec![("/health", 200, r#"{"status":"healthy"}"#)]).await;
        candidates.push(DiscoveryCandidate {
            base_url: format!("http://127.0.0.1:{port}"),
            api_keys: Vec::new(),
            source: "healthy".to_string(),
        });

        let started = Instant::now();
        let found = probe_candidates(&candidates).await.expect("healthy port");
        let elapsed = started.elapsed();
        assert_eq!(found.source, "healthy");
        assert!(elapsed <= Duration::from_millis(750), "{elapsed:?}");
    }

    #[test]
    fn reads_server_app_keys_from_settings_then_key_file() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let write = |rel: &str, body: &str| {
            let path = home.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        assert!(api_keys_in_home(home).is_empty());

        write(".omlx/settings.json", r#"{"version":1,"auth":{"api_key":" sk-app "}}"#);
        write("Library/Application Support/oMLX/settings.json", r#"{"api_key":"sk-support"}"#);
        write(".omlx/lan.key", "sk-app\n");
        assert_eq!(api_keys_in_home(home), ["sk-app", "sk-support"]);

        // A null key (scrubbed, or never set) and a broken file are no key at all.
        write(".omlx/settings.json", r#"{"auth":{"api_key":null}}"#);
        write("Library/Application Support/oMLX/settings.json", "{not json");
        assert_eq!(api_keys_in_home(home), ["sk-app"]);
    }
}
