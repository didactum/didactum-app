//! Auto-discovery of an already-running local oMLX server or cluster router.
//!
//! Checks explicit environment variables first, then probes well-known loopback
//! ports so Didactum uses an existing oMLX + Inkling installation instead of
//! prompting the user to install or re-download weights.

use std::path::PathBuf;
use std::time::Duration;

use http::Method;
use serde_json::Value;

use crate::http::Server;

const PROBE_TIMEOUT: Duration = Duration::from_millis(600);

/// An already-running oMLX endpoint discovered in the host environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub base_url: String,
    pub api_key: Option<String>,
    pub source: String,
}

/// One candidate endpoint to probe during discovery.
#[derive(Debug, Clone)]
pub struct DiscoveryCandidate {
    pub base_url: String,
    pub api_key: Option<String>,
    pub source: String,
}

/// Whether `DIDACTUM_DISABLE_AUTODISCOVER` disables loopback port probing.
pub(crate) fn autodiscover_disabled() -> bool {
    std::env::var("DIDACTUM_DISABLE_AUTODISCOVER")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

/// Discover an already-running oMLX endpoint from environment variables or
/// well-known loopback ports (`8094` router, `8000` oMLX.app, `8092` replica, `18420` default).
///
/// Set `DIDACTUM_DISABLE_AUTODISCOVER=1` to skip loopback probing (useful in hermetic tests).
pub async fn discover_running_omlx() -> Option<DiscoveredServer> {
    if let Some(configured) = env_configured_server() {
        return Some(configured);
    }
    if autodiscover_disabled() {
        return None;
    }

    let env_key = read_env_api_key();
    let lan_key = read_lan_key_file();
    let fallback_key = env_key.clone().or(lan_key);

    let mut candidates = vec![
        DiscoveryCandidate {
            base_url: "http://127.0.0.1:8094".to_string(),
            api_key: fallback_key.clone(),
            source: "local oMLX router (127.0.0.1:8094)".to_string(),
        },
        DiscoveryCandidate {
            base_url: "http://127.0.0.1:8000".to_string(),
            api_key: fallback_key.clone(),
            source: "running oMLX (127.0.0.1:8000)".to_string(),
        },
        DiscoveryCandidate {
            base_url: "http://127.0.0.1:8092".to_string(),
            api_key: fallback_key,
            source: "running oMLX (127.0.0.1:8092)".to_string(),
        },
        DiscoveryCandidate {
            base_url: "http://127.0.0.1:18420".to_string(),
            api_key: env_key,
            source: "running oMLX (127.0.0.1:18420)".to_string(),
        },
    ];
    // Preserve order and avoid duplicate URLs.
    candidates.dedup_by(|a, b| a.base_url == b.base_url);

    probe_candidates(&candidates).await
}

/// Probe a list of candidate endpoints in priority order, returning the first
/// one that proves itself to be an oMLX / OpenAI-compatible model server.
pub async fn probe_candidates(candidates: &[DiscoveryCandidate]) -> Option<DiscoveredServer> {
    for cand in candidates {
        let base_url = normalize_base_url(&cand.base_url);
        if base_url.is_empty() {
            continue;
        }
        let server = Server {
            base_url: base_url.clone(),
            api_key: cand.api_key.clone(),
        };
        if looks_like_omlx(&server).await {
            return Some(DiscoveredServer {
                base_url,
                api_key: cand.api_key.clone(),
                source: cand.source.clone(),
            });
        }
    }
    None
}

/// Check explicit environment overrides (`DIDACTUM_OMLX_URL`, `OMLX_BASE_URL`, `OMLX_URL`).
pub fn env_configured_server() -> Option<DiscoveredServer> {
    let api_key = read_env_api_key();
    for (var, source) in [
        ("DIDACTUM_OMLX_URL", "configured endpoint"),
        ("OMLX_BASE_URL", "environment (OMLX_BASE_URL)"),
        ("OMLX_URL", "environment (OMLX_URL)"),
    ] {
        if let Ok(raw) = std::env::var(var) {
            let base_url = normalize_base_url(&raw);
            if !base_url.is_empty() {
                return Some(DiscoveredServer {
                    base_url,
                    api_key,
                    source: source.to_string(),
                });
            }
        }
    }
    None
}

fn read_env_api_key() -> Option<String> {
    for var in ["DIDACTUM_OMLX_API_KEY", "OMLX_API_KEY"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn read_lan_key_file() -> Option<String> {
    let home = dirs::home_dir()?;
    let path: PathBuf = home.join(".omlx/lan.key");
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/v1")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

/// Verify that an HTTP server on a candidate port actually speaks the oMLX /
/// OpenAI models protocol (prevents false positives on unrelated local dev servers).
async fn looks_like_omlx(server: &Server) -> bool {
    // 1. Check `/health` first (fast and exposes `engine_pool` / `default_model` / `loading`).
    if let Ok((status, body)) = server
        .call_within(Method::GET, "/health", None, PROBE_TIMEOUT)
        .await
    {
        if is_omlx_health(status, &body) {
            return true;
        }
        // A generic `{ "status": "ok" }` might be another service; confirm via `/v1/models`.
        if status == 200 {
            if let Ok((200, models)) = server
                .call_within(Method::GET, "/v1/models", None, PROBE_TIMEOUT)
                .await
            {
                if is_openai_models_list(&models) {
                    return true;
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
            return true;
        }
    }
    if let Ok((200, body)) = server
        .call_within(Method::GET, "/v1/models", None, PROBE_TIMEOUT)
        .await
    {
        if is_openai_models_list(&body) {
            return true;
        }
    }

    false
}

fn is_omlx_health(status: u16, body: &Value) -> bool {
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
    async fn discovers_omlx_and_skips_unrelated_http_servers() {
        let random_port = spawn_one_shot_http(vec![
            ("/health", 200, r#"{"status":"ok","app":"unrelated"}"#),
            ("/v1/models", 404, r#"{"error":"nope"}"#),
            ("/v1/models/status", 404, r#"{"error":"nope"}"#),
        ])
        .await;

        let omlx_port = spawn_one_shot_http(vec![(
            "/health",
            200,
            r#"{"status":"healthy","default_model":"Inkling-2-Mini-oQ4e-mtp","engine_pool":{"loaded_count":1}}"#,
        )])
        .await;

        let found = probe_candidates(&[
            DiscoveryCandidate {
                base_url: format!("http://127.0.0.1:{random_port}"),
                api_key: None,
                source: "unrelated".to_string(),
            },
            DiscoveryCandidate {
                base_url: format!("http://127.0.0.1:{omlx_port}"),
                api_key: None,
                source: "local oMLX router".to_string(),
            },
        ])
        .await
        .expect("must discover oMLX server");

        assert_eq!(found.base_url, format!("http://127.0.0.1:{omlx_port}"));
        assert_eq!(found.source, "local oMLX router");
    }
}
