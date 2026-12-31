//! Ephemeral on-demand LAN file drop ("Attach → From phone").
//!
//! Spawns a lightweight local HTTP server only while the learner has the QR popover open,
//! authenticates uploads with a fresh 128-bit per-session token in the URL, stores incoming files
//! through the exact same attachment pipeline as local file picks, emits
//! [`AppEvent::PhoneDropAttached`] so chips appear directly in the composer, and shuts down as
//! soon as the popover closes or the idle timeout elapses.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use protocol::constants::limits;
use protocol::{ApiError, AttachmentRecord};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::state::{AppEvent, AppState};

pub const EVENT_PHONE_DROP_ATTACHED: &str = protocol::brand_msg!("phone-drop-attached");

const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_CONNECTIONS: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PhoneDropSession {
    pub url: String,
    pub qr_svg: String,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneDropAttachedEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub attachment: AttachmentRecord,
}

struct ActiveDrop {
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl ActiveDrop {
    fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        self.task.abort();
    }
}

/// Manages at most one active ephemeral LAN phone-drop listener.
#[derive(Default)]
pub struct PhoneDropServer {
    active: Mutex<Option<ActiveDrop>>,
}

impl std::fmt::Debug for PhoneDropServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let running = self
            .active
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        f.debug_struct("PhoneDropServer")
            .field("running", &running)
            .finish()
    }
}

impl PhoneDropServer {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn start(
        &self,
        state: Arc<AppState>,
        conversation_id: Option<String>,
    ) -> Result<PhoneDropSession, ApiError> {
        self.stop();

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
            .await
            .map_err(|e| ApiError::internal(format!("failed to start phone attach listener: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| ApiError::internal(format!("failed to read phone attach port: {e}")))?
            .port();

        let lan_ip = tokio::task::spawn_blocking(crate::cast::detect_lan_ipv4)
            .await
            .unwrap_or(Ipv4Addr::LOCALHOST);

        let mut raw_token = [0u8; 16];
        OsRng.fill_bytes(&mut raw_token);
        let token = hex::encode(raw_token);

        let url = format!("http://{lan_ip}:{port}/d/{token}");
        let qr_svg = crate::cast::render_qr_svg(&url);

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let token_for_task = token.clone();
        let state_for_task = Arc::clone(&state);

        let task = tokio::spawn(run_phone_drop_accept_loop(
            listener,
            token_for_task,
            state_for_task,
            conversation_id,
            shutdown_rx,
            MAX_CONNECTIONS,
        ));

        let mut guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(ActiveDrop {
            shutdown: Some(shutdown_tx),
            task,
        });

        Ok(PhoneDropSession { url, qr_svg, token })
    }

    pub fn stop(&self) {
        let prev = {
            let mut guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            guard.take()
        };
        if let Some(active) = prev {
            active.stop();
        }
    }
}

impl Drop for PhoneDropServer {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn run_phone_drop_accept_loop(
    listener: TcpListener,
    token: String,
    state: Arc<AppState>,
    conversation_id: Option<String>,
    mut shutdown_rx: oneshot::Receiver<()>,
    max_connections: usize,
) {
    let permits = Arc::new(Semaphore::new(max_connections));
    let mut connections = JoinSet::new();
    let deadline = tokio::time::sleep(IDLE_TIMEOUT);
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => break,
            _ = &mut deadline => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else {
                    break;
                };
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    tracing::warn!("phone-drop server is at its connection limit");
                    continue;
                };
                let io = TokioIo::new(stream);
                let tok = token.clone();
                let st = Arc::clone(&state);
                let conv = conversation_id.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    let svc = service_fn(move |req| {
                        handle_request(req, tok.clone(), Arc::clone(&st), conv.clone())
                    });
                    let _ = http1::Builder::new().serve_connection(io, svc).await;
                });
            }
        }
    }
    connections.shutdown().await;
}

fn text_response(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("Content-Type", content_type)
        .header("Cache-Control", "no-store")
        .body(Full::new(body.into()))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn handle_request(
    req: Request<Incoming>,
    expected_token: String,
    state: Arc<AppState>,
    conversation_id: Option<String>,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let path = req.uri().path();
    let base = format!("/d/{expected_token}");
    let upload_path = format!("{base}/upload");

    if req.method() == Method::GET && path == base {
        let html = build_upload_page(&expected_token);
        return Ok(text_response(StatusCode::OK, "text/html; charset=utf-8", html));
    }

    if req.method() == Method::POST && path == upload_path {
        if state.kiosk.is_active() && !state.kiosk.allow_airdrop() {
            return Ok(text_response(
                StatusCode::FORBIDDEN,
                "application/json",
                r#"{"error":"File transfer is turned off for this Kiosk session."}"#,
            ));
        }
        let raw_name = req
            .headers()
            .get("x-filename")
            .and_then(|v| v.to_str().ok())
            .map(percent_decode)
            .unwrap_or_else(|| "photo.jpg".to_string());
        let mime_type = req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or("").trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_string());

        let safe_filename = match crate::commands::sanitize_filename(&raw_name) {
            Ok(name) => name,
            Err(err) => {
                let body = serde_json::json!({ "error": err.message }).to_string();
                return Ok(text_response(StatusCode::BAD_REQUEST, "application/json", body));
            }
        };

        let max_bytes = usize::try_from(limits::ATTACHMENT_BYTES).unwrap_or(usize::MAX);
        let limited = Limited::new(req.into_body(), max_bytes);
        let collected = match limited.collect().await {
            Ok(c) => c.to_bytes(),
            Err(_) => {
                return Ok(text_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "application/json",
                    r#"{"error":"File exceeds maximum attachment size."}"#,
                ));
            }
        };

        if collected.is_empty() {
            return Ok(text_response(
                StatusCode::BAD_REQUEST,
                "application/json",
                r#"{"error":"Uploaded file is empty."}"#,
            ));
        }

        match crate::commands::store_attachment_record(
            &state,
            conversation_id.clone(),
            safe_filename,
            mime_type,
            collected.to_vec(),
        )
        .await
        {
            Ok(record) => {
                let fname = record.filename.clone();
                state.emit(AppEvent::PhoneDropAttached(PhoneDropAttachedEvent {
                    conversation_id,
                    attachment: record,
                }));
                let body = serde_json::json!({ "ok": true, "filename": fname }).to_string();
                return Ok(text_response(StatusCode::OK, "application/json", body));
            }
            Err(err) => {
                let body = serde_json::json!({ "error": err.message }).to_string();
                return Ok(text_response(StatusCode::BAD_REQUEST, "application/json", body));
            }
        }
    }

    Ok(text_response(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "Not found"))
}

fn build_upload_page(token: &str) -> String {
    use protocol::constants::files::{FileKind, FILE_TYPES};
    let accept = FILE_TYPES
        .iter()
        .filter(|(_, _, kind)| *kind != FileKind::Asset)
        .fold("image/*".to_string(), |list, (ext, _, _)| format!("{list},.{ext}"));
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<title>Send to Didactum</title>
<style>
  :root {{ color-scheme: light dark; --bg: #f6f3ec; --card: #fffdf8; --fg: #1f1e1b; --muted: #6b675e; --accent: #b88b3b; --on-accent: #181611; --line: rgba(31,30,27,.12); --good: #2d7a4b; --bad: #b23a3a; }}
  @media (prefers-color-scheme: dark) {{ :root {{ --bg: #141917; --card: #1b221f; --fg: #eceae2; --muted: #9da39a; --accent: #d9b465; --on-accent: #141917; --line: rgba(236,234,226,.12); --good: #6ec48d; --bad: #e37b7b; }} }}
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; min-height: 100svh; display: grid; place-items: center; padding: 20px; background: var(--bg); color: var(--fg); font: 16px/1.45 -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif; }}
  main {{ width: min(100%, 400px); background: var(--card); border: 1px solid var(--line); border-radius: 18px; padding: 24px; text-align: center; box-shadow: 0 12px 32px rgba(0,0,0,.08); }}
  h1 {{ margin: 0 0 6px; font-size: 20px; font-weight: 600; }}
  p {{ margin: 0 0 20px; color: var(--muted); font-size: 14px; }}
  .pick {{ display: inline-flex; align-items: center; justify-content: center; width: 100%; padding: 14px 18px; border-radius: 12px; background: var(--accent); color: var(--on-accent); font-weight: 600; font-size: 16px; cursor: pointer; border: 0; }}
  input[type=file] {{ display: none; }}
  ul {{ list-style: none; padding: 0; margin: 16px 0 0; text-align: left; display: grid; gap: 8px; }}
  li {{ display: flex; justify-content: space-between; gap: 10px; padding: 10px 12px; border-radius: 10px; border: 1px solid var(--line); font-size: 14px; }}
  li .name {{ overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }}
  li .st {{ flex-shrink: 0; font-weight: 500; }}
  li.ok .st {{ color: var(--good); }}
  li.err .st {{ color: var(--bad); }}
</style>
</head>
<body>
<main>
  <h1>Send to Didactum</h1>
  <p>Pick photos, PDFs, or notes from this device. They appear right in your chat.</p>
  <label class="pick">
    Choose photos or files
    <input id="f" type="file" multiple accept="{accept}">
  </label>
  <ul id="list"></ul>
</main>
<script>
const input = document.getElementById('f');
const list = document.getElementById('list');
input.addEventListener('change', async () => {{
  const files = Array.from(input.files || []);
  input.value = '';
  for (const file of files) {{
    const li = document.createElement('li');
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = file.name;
    const st = document.createElement('span');
    st.className = 'st';
    st.textContent = 'Sending…';
    li.append(name, st);
    list.prepend(li);
    try {{
      const res = await fetch('/d/{token}/upload', {{
        method: 'POST',
        headers: {{
          'X-Filename': encodeURIComponent(file.name),
          'Content-Type': file.type || 'application/octet-stream'
        }},
        body: file
      }});
      const body = await res.json().catch(() => ({{}}));
      if (!res.ok) throw new Error(body.error || ('HTTP ' + res.status));
      li.className = 'ok';
      st.textContent = 'Attached';
    }} catch (err) {{
      li.className = 'err';
      st.textContent = (err && err.message) ? err.message : 'Failed';
    }}
  }}
}});
</script>
</body>
</html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppStateConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn http_raw(port: u16, req: &[u8]) -> String {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .expect("connect");
        s.write_all(req).await.expect("write");
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.expect("read");
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn phone_drop_serves_upload_page_accepts_file_and_blocks_wrong_token() {
        let tmp = std::env::temp_dir().join(format!("didactum-pdrop-{}", uuid::Uuid::new_v4()));
        let state = Arc::new(
            AppState::init(AppStateConfig {
                data_dir: tmp.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );
        let mut rx = state.event_tx.subscribe();
        let session = state
            .phone_drop
            .start(Arc::clone(&state), None)
            .await
            .expect("start phone drop");
        assert!(session.qr_svg.contains("<svg"));

        let port: u16 = session
            .url
            .split(':')
            .nth(2)
            .and_then(|s| s.split('/').next())
            .and_then(|p| p.parse().ok())
            .expect("port in url");

        // 1. Valid GET returns upload HTML.
        let get_req = format!(
            "GET /d/{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            session.token
        );
        let resp = http_raw(port, get_req.as_bytes()).await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "unexpected: {resp}");
        assert!(resp.contains("Send to Didactum"));

        // 2. Wrong token returns 404.
        let bad_req = "GET /d/wrongtoken HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        let bad_resp = http_raw(port, bad_req.as_bytes()).await;
        assert!(bad_resp.starts_with("HTTP/1.1 404"), "unexpected: {bad_resp}");

        // 3. Valid POST uploads a plain-text study note, persists it, and emits PhoneDropAttached.
        let body = b"Handwritten notes from phone";
        let post_req = format!(
            "POST /d/{}/upload HTTP/1.1\r\nHost: localhost\r\nX-Filename: notes.txt\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            session.token,
            body.len()
        );
        let mut wire = post_req.into_bytes();
        wire.extend_from_slice(body);
        let post_resp = http_raw(port, &wire).await;
        assert!(post_resp.starts_with("HTTP/1.1 200 OK"), "unexpected: {post_resp}");
        assert!(post_resp.contains("\"ok\":true"));

        // Verify event emitted with attachment record.
        let ev = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(AppEvent::PhoneDropAttached(e)) = rx.recv().await {
                    return e;
                }
            }
        })
        .await
        .expect("PhoneDropAttached event emitted");
        assert_eq!(ev.attachment.filename, "notes.txt");

        state.phone_drop.stop();
        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn phone_drop_enforces_connection_semaphore_cap() {
        assert_eq!(MAX_CONNECTIONS, 128);
        let tmp = std::env::temp_dir().join(format!("didactum-pdrop-sem-{}", uuid::Uuid::new_v4()));
        let state = Arc::new(
            AppState::init(AppStateConfig {
                data_dir: tmp.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init state"),
        );
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "tok-cap-test".to_string();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let task = tokio::spawn(run_phone_drop_accept_loop(
            listener,
            token.clone(),
            Arc::clone(&state),
            None,
            shutdown_rx,
            2,
        ));

        let c1 = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
        let c2 = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        let req = format!("GET /d/{token} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let mut c3 = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
        c3.write_all(req.as_bytes()).await.unwrap();
        let mut rejected = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(1), c3.read_to_end(&mut rejected))
            .await
            .expect("capped phone-drop connection must close promptly");
        assert!(
            rejected.is_empty(),
            "3rd phone-drop connection past Semaphore limit must be dropped, got: {}",
            String::from_utf8_lossy(&rejected)
        );

        drop(c1);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let ok = http_raw(port, req.as_bytes()).await;
        assert!(ok.starts_with("HTTP/1.1 200 OK"), "unexpected: {ok}");

        drop(c2);
        let _ = shutdown_tx.send(());
        let _ = task.await;
        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
