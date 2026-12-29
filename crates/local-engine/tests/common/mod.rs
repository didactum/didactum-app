//! A tiny loopback HTTP server and helpers shared by the integration tests.
#![allow(dead_code)]

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use local_engine::ProgressSink;
use protocol::InstallProgress;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone)]
pub enum Route {
    /// Served with `Range` support.
    Body(Vec<u8>),
    Redirect(String),
    Status(&'static str, Vec<u8>),
}

pub struct Server {
    pub url: String,
    pub routes: Arc<Mutex<HashMap<String, Route>>>,
    /// `path` or `path bytes=N-`.
    pub requests: Arc<Mutex<Vec<String>>>,
    /// Request line and headers, lowercased.
    pub heads: Arc<Mutex<Vec<String>>>,
    /// When set, `/v1/...` answers 401 unless sent `Authorization: Bearer <key>`, like an
    /// A server with `auth.api_key` in its settings.
    pub bearer: Arc<Mutex<Option<String>>>,
}

impl Server {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let routes: Arc<Mutex<HashMap<String, Route>>> = Arc::default();
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let heads: Arc<Mutex<Vec<String>>> = Arc::default();
        let (shared_routes, shared_requests) = (routes.clone(), requests.clone());
        let shared_heads = heads.clone();
        let bearer: Arc<Mutex<Option<String>>> = Arc::default();
        let shared_bearer = bearer.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                let mut buffer = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(n) if n > 0 => head.extend_from_slice(&buffer[..n]),
                        _ => break,
                    }
                }
                // Drain any body: closing with unread data would reset the client.
                let end = head.windows(4).position(|w| w == b"\r\n\r\n");
                let mut body_read = end.map_or(0, |end| head.len() - end - 4);
                let head = String::from_utf8_lossy(&head[..end.unwrap_or(head.len())]).to_string();
                let length: usize = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: ")?.parse().ok())
                    .unwrap_or(0);
                while body_read < length {
                    match stream.read(&mut buffer).await {
                        Ok(n) if n > 0 => body_read += n,
                        _ => break,
                    }
                }
                shared_heads.lock().unwrap().push(head.to_ascii_lowercase());
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let from: Option<usize> = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("range: bytes=")
                            .map(String::from)
                    })
                    .and_then(|v| v.trim_end_matches('-').parse().ok());
                shared_requests.lock().unwrap().push(match from {
                    Some(from) => format!("{path} bytes={from}-"),
                    None => path.clone(),
                });
                let wanted = shared_bearer.lock().unwrap().clone();
                let refused = wanted.is_some_and(|key| {
                    path.starts_with("/v1/")
                        && !head
                            .to_ascii_lowercase()
                            .lines()
                            .any(|l| l == format!("authorization: bearer {}", key.to_ascii_lowercase()))
                });
                let route = if refused {
                    Some(Route::Status(
                        "401 Unauthorized",
                        br#"{"error":{"message":"Invalid API key","type":"authentication_error"}}"#.to_vec(),
                    ))
                } else {
                    shared_routes.lock().unwrap().get(&path).cloned()
                };
                let (status, extra, body) = match route {
                    Some(Route::Status(status, body)) => (status, String::new(), body),
                    Some(Route::Body(body)) => match from {
                        Some(from) => ("206 Partial Content", String::new(), body[from..].to_vec()),
                        None => ("200 OK", String::new(), body),
                    },
                    Some(Route::Redirect(to)) => (
                        "307 Temporary Redirect",
                        format!("Location: {to}\r\n"),
                        Vec::new(),
                    ),
                    None => ("404 Not Found", String::new(), Vec::new()),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                // A client that gave up is the client's business.
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            }
        });
        Self {
            url,
            routes,
            requests,
            heads,
            bearer,
        }
    }

    /// Require `key` on `/v1/...`, as a keyed server does once it has an API key.
    pub fn require_bearer(&self, key: &str) {
        *self.bearer.lock().unwrap() = Some(key.to_string());
    }

    pub fn put(&self, path: &str, route: Route) {
        self.routes.lock().unwrap().insert(path.to_string(), route);
    }

    pub fn json(&self, path: &str, value: serde_json::Value) {
        self.put(path, Route::Body(value.to_string().into_bytes()));
    }
}

pub fn script(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

pub fn recorder() -> (ProgressSink, Arc<Mutex<Vec<InstallProgress>>>) {
    let events: Arc<Mutex<Vec<InstallProgress>>> = Arc::default();
    let sink = events.clone();
    (
        Arc::new(move |event| sink.lock().unwrap().push(event)),
        events,
    )
}
