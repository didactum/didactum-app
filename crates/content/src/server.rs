//! Loopback HTTP/1.1 server for sandboxed explainer iframes.
//!
//! Deliberately tiny: `GET`/`HEAD` only, one request per connection, no cookies. A page is
//! reachable only through an unguessable showing token, and only under a loopback `Host`
//! (which defeats DNS rebinding).

use std::sync::Arc;
use std::time::Duration;

use protocol::constants::PROTOCOL_VERSION;
use protocol::validation::{fallback_sandbox_csp, page_csp};
use protocol::{brand, IframeBootstrap};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::error::ContentError;
use crate::html::{build_bootstrap_tags, inject_html_bytes, sanitize_runtime_version};
use crate::range::{evaluate_range, RangeOutcome};
use crate::showing::{Showing, ShowingRegistry};
use crate::store::{BlobStore, StoreSlot, StoredBlob};
use crate::{
    new_runtime_override_slot, read_runtime_override, write_runtime_override,
    active_sibling, RuntimeAssetsOverride, RuntimeAssetsSlot, KIT_CSS, KIT_JS, LAZY_SIBLINGS,
    RUNTIME_JS, RUNTIME_VERSION,
};

const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_CONNECTIONS: usize = 128;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// A paused media element can stall a response for a long while.
const WRITE_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const DRAIN_MAX_BYTES: usize = 256 * 1024;
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const NO_STORE: &str = "no-store";

/// A running content server. Dropping it stops the server too.
#[derive(Debug)]
pub struct ContentServerHandle {
    pub port: u16,
    /// `http://127.0.0.1:<port>`
    pub origin: String,
    pub registry: Arc<ShowingRegistry>,
    runtime_override: RuntimeAssetsSlot,
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct Context {
    store: Arc<StoreSlot>,
    registry: Arc<ShowingRegistry>,
    runtime_override: RuntimeAssetsSlot,
    app_origins: Vec<String>,
    hosts: [String; 2],
}

impl ContentServerHandle {
    /// Binds an ephemeral loopback port and serves until shut down.
    ///
    /// `app_origins` are the only origins allowed to frame a page and to receive its
    /// handshake.
    pub async fn spawn(
        store: Arc<BlobStore>,
        app_origins: Vec<String>,
    ) -> Result<Self, ContentError> {
        Self::spawn_with_slot(Arc::new(StoreSlot::new(store)), app_origins).await
    }

    /// Like [`Self::spawn`], but serves whichever store the slot holds at each request, so the
    /// owner can swap the store (one learner's files for another's) without a new port.
    pub async fn spawn_with_slot(
        store: Arc<StoreSlot>,
        app_origins: Vec<String>,
    ) -> Result<Self, ContentError> {
        if let Some(bad) = app_origins.iter().find(|o| !is_origin(o)) {
            return Err(ContentError::BadPath(format!(
                "invalid app origin: {bad:?}"
            )));
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let registry = Arc::new(ShowingRegistry::new());
        let runtime_override = new_runtime_override_slot();
        let context = Arc::new(Context {
            store,
            registry: registry.clone(),
            runtime_override: Arc::clone(&runtime_override),
            app_origins,
            hosts: [format!("127.0.0.1:{port}"), format!("localhost:{port}")],
        });
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(accept_loop(listener, context, stopped));
        Ok(Self {
            port,
            origin: format!("http://127.0.0.1:{port}"),
            registry,
            runtime_override,
            stop,
            task: Some(task),
        })
    }

    /// Atomically installs or clears an in-memory Study Kit & Sandbox runtime override.
    /// Takes effect on the very next HTTP request with zero server restart.
    pub fn set_runtime_override(&self, override_assets: Option<RuntimeAssetsOverride>) {
        write_runtime_override(&self.runtime_override, override_assets);
    }

    /// Returns the shared override slot so callers (e.g. export helpers) can read or swap
    /// the active runtime assets without locking the server handle.
    pub fn runtime_override_slot(&self) -> RuntimeAssetsSlot {
        Arc::clone(&self.runtime_override)
    }

    /// Returns the currently installed runtime override, if any.
    pub fn runtime_override(&self) -> Option<RuntimeAssetsOverride> {
        read_runtime_override(&self.runtime_override)
    }

    /// The iframe `src` for a showing.
    pub fn showing_url(&self, showing: &Showing) -> String {
        format!("{}/s/{}/v/{}/", self.origin, showing.token, showing.version)
    }

    /// Stops accepting, drops open connections and releases the port.
    pub async fn shutdown(&mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

fn is_origin(origin: &str) -> bool {
    origin.contains("://")
        && origin
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b',' | b'"' | b'\'' | b'*'))
}

async fn accept_loop(
    listener: TcpListener,
    context: Arc<Context>,
    mut stopped: watch::Receiver<bool>,
) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            // Fires on `shutdown()` and when the handle is dropped.
            _ = stopped.changed() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                        tracing::warn!("content server is at its connection limit");
                        continue;
                    };
                    let context = context.clone();
                    connections.spawn(async move {
                        serve_connection(stream, context).await;
                        drop(permit);
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "content server accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
        }
    }
    connections.shutdown().await;
}

#[derive(Debug)]
struct Request {
    method: String,
    target: String,
    version: u8,
    headers: Vec<(String, Vec<u8>)>,
}

impl Request {
    fn header_values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [u8]> {
        self.headers
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }

    fn header<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        let value = self.header_values(name).next();
        value.and_then(|v| std::str::from_utf8(v).ok())
    }
}

enum Head {
    Request(Request),
    Malformed,
    TooLarge,
    Closed,
}

fn parse_head(buf: &[u8]) -> Option<Head> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut parsed = httparse::Request::new(&mut headers);
    let length = match parsed.parse(buf) {
        Ok(httparse::Status::Complete(length)) => length,
        Ok(httparse::Status::Partial) => return None,
        Err(httparse::Error::TooManyHeaders) => return Some(Head::TooLarge),
        Err(_) => return Some(Head::Malformed),
    };
    if length > MAX_HEAD_BYTES {
        return Some(Head::TooLarge);
    }
    // httparse tolerates bare LF line endings; we do not.
    let head = &buf[..length];
    if (0..head.len()).any(|i| head[i] == b'\n' && (i == 0 || head[i - 1] != b'\r')) {
        return Some(Head::Malformed);
    }
    let (Some(method), Some(target), Some(version)) = (parsed.method, parsed.path, parsed.version)
    else {
        return Some(Head::Malformed);
    };
    Some(Head::Request(Request {
        method: method.to_string(),
        target: target.to_string(),
        version,
        headers: parsed
            .headers
            .iter()
            .map(|h| (h.name.to_string(), h.value.to_vec()))
            .collect(),
    }))
}

async fn read_head(stream: &mut TcpStream) -> Head {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    loop {
        let read = match stream.read(&mut chunk).await {
            Ok(0) if buf.is_empty() => return Head::Closed,
            Ok(0) => return Head::Malformed,
            Ok(n) => n,
            Err(_) => return Head::Closed,
        };
        buf.extend_from_slice(&chunk[..read]);
        if let Some(head) = parse_head(&buf) {
            return head;
        }
        if buf.len() >= MAX_HEAD_BYTES {
            return Head::TooLarge;
        }
    }
}

struct Response {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Response {
    fn new(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body,
        }
    }

    fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    fn error(status: u16, app_origins: &[String]) -> Self {
        Self::new(
            status,
            format!("{status} {}\n", reason(status)).into_bytes(),
        )
        .with("Content-Type", "text/plain; charset=utf-8")
        .with("Cache-Control", NO_STORE)
        .with("Content-Security-Policy", fallback_sandbox_csp(app_origins))
    }
}

fn reason(status: u16) -> &'static str {
    http::StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("Error")
}

async fn serve_connection(mut stream: TcpStream, context: Arc<Context>) {
    let head = match timeout(HEAD_TIMEOUT, read_head(&mut stream)).await {
        Ok(head) => head,
        Err(_) => return,
    };
    let mut head_only = false;
    let response = match head {
        Head::Closed => return,
        Head::Malformed => Response::error(400, &context.app_origins),
        Head::TooLarge => Response::error(431, &context.app_origins),
        Head::Request(request) => {
            head_only = request.method == "HEAD";
            // Disk reads, hashing and injection stay off the async workers.
            let ctx = context.clone();
            tokio::task::spawn_blocking(move || respond(&request, &ctx))
                .await
                .unwrap_or_else(|_| Response::error(500, &context.app_origins))
        }
    };
    if write_response(&mut stream, response, head_only)
        .await
        .is_ok()
    {
        close_gracefully(stream).await;
    }
}

async fn write_response(
    stream: &mut TcpStream,
    response: Response,
    head_only: bool,
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason(response.status)
    );
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        response.body.len()
    ));
    let body: &[u8] = if head_only { &[] } else { &response.body };
    for chunk in std::iter::once(head.as_bytes()).chain(body.chunks(64 * 1024)) {
        timeout(WRITE_IDLE_TIMEOUT, stream.write_all(chunk))
            .await
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
    }
    Ok(())
}

/// Closing with unread input sends a reset, which can destroy the response in flight.
async fn close_gracefully(mut stream: TcpStream) {
    let _ = stream.shutdown().await;
    let _ = timeout(DRAIN_TIMEOUT, async {
        let mut sink = [0u8; 4096];
        let mut drained = 0;
        while drained < DRAIN_MAX_BYTES {
            match stream.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(n) => drained += n,
            }
        }
    })
    .await;
}

fn respond(request: &Request, context: &Context) -> Response {
    let origins = &context.app_origins;
    let error = |status| Response::error(status, origins);

    if request.version != 1 {
        return error(400);
    }
    let mut hosts = request.header_values("host");
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return error(400);
    };
    let Some(host) = context
        .hosts
        .iter()
        .find(|allowed| host.eq_ignore_ascii_case(allowed.as_bytes()))
    else {
        return error(421);
    };
    if request.method != "GET" && request.method != "HEAD" {
        return error(405).with("Allow", "GET, HEAD");
    }

    let (path, query) = match request.target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (request.target.as_str(), None),
    };
    let Some(segments) = decode_path(path) else {
        return error(400);
    };
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    let asset_root = brand::RUNTIME_PATH_PREFIX.trim_start_matches('/');

    match segments.as_slice() {
        [root, name] if *root == asset_root => shared_asset(name, context),
        ["a", token, "p", page] => attachment_page(context, token, page),
        ["s", token, "v", version, rest @ ..] => {
            let Some(showing) = context
                .registry
                .resolve(token)
                .filter(|s| s.version.to_string() == *version)
            else {
                return error(404);
            };
            match rest {
                // Without the slash, relative links in the page would resolve one level up.
                [] => {
                    let mut location = format!("/s/{}/v/{}/", showing.token, showing.version);
                    if let Some(query) = query {
                        location.push('?');
                        location.push_str(query);
                    }
                    Response::new(303, Vec::new())
                        .with("Location", location)
                        .with("Cache-Control", NO_STORE)
                        .with("Content-Security-Policy", fallback_sandbox_csp(origins))
                }
                [""] => explainer_file(request, context, host, showing, "index.html"),
                _ if rest.last() == Some(&"") => error(404),
                _ => explainer_file(request, context, host, showing, &rest.join("/")),
            }
        }
        _ => error(404),
    }
}

/// Percent-decodes a path into segments. Only the last segment may be empty (a trailing
/// slash). Returns `None` for traversal, encoded separators and other tricks.
fn decode_path(path: &str) -> Option<Vec<String>> {
    let rest = path.strip_prefix('/')?;
    if rest.contains('#') {
        return None;
    }
    let raw: Vec<&str> = rest.split('/').collect();
    let mut segments = Vec::with_capacity(raw.len());
    for (index, segment) in raw.iter().enumerate() {
        let decoded = percent_decode(segment)?;
        let last = index + 1 == raw.len();
        if (decoded.is_empty() && !last)
            || decoded == "."
            || decoded == ".."
            || decoded
                .chars()
                .any(|c| c == '/' || c == '\\' || c.is_control())
        {
            return None;
        }
        segments.push(decoded);
    }
    Some(segments)
}

fn percent_decode(segment: &str) -> Option<String> {
    let mut bytes = segment.bytes();
    let mut out = Vec::with_capacity(segment.len());
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let high = char::from(bytes.next()?).to_digit(16)?;
        let low = char::from(bytes.next()?).to_digit(16)?;
        out.push((high * 16 + low) as u8);
    }
    String::from_utf8(out).ok()
}

/// The lazy sibling (`solve`, `labs`, `ask`, `stage`) that `name` asks for under version `ver`.
fn lazy_sibling<'a>(
    name: &str,
    ver: &str,
    hot: Option<&'a RuntimeAssetsOverride>,
) -> Option<(&'a [u8], &'static str)> {
    let file = LAZY_SIBLINGS.iter().find(|file| {
        file.split_once('.')
            .is_some_and(|(stem, ext)| name == format!("{stem}.{ver}.{ext}"))
    })?;
    let bytes = active_sibling(hot, file);
    let content_type = if file.ends_with(".css") {
        "text/css; charset=utf-8"
    } else {
        "text/javascript; charset=utf-8"
    };
    (!bytes.is_empty()).then_some((bytes, content_type))
}

/// The embedded or hot-swapped runtime and study kit. Only the active version exists,
/// so a cached entry can never hold the wrong bytes.
fn shared_asset(name: &str, context: &Context) -> Response {
    let app_origins = &context.app_origins;
    if let Some(ov) = read_runtime_override(&context.runtime_override) {
        let ver = sanitize_runtime_version(&ov.version);
        let found = if name == format!("runtime.{ver}.js") {
            Some((Arc::clone(&ov.runtime_js), "text/javascript; charset=utf-8"))
        } else if name == format!("kit.{ver}.js") {
            Some((Arc::clone(&ov.kit_js), "text/javascript; charset=utf-8"))
        } else if name == format!("kit.{ver}.css") {
            Some((Arc::clone(&ov.kit_css), "text/css; charset=utf-8"))
        } else {
            lazy_sibling(name, &ver, Some(&ov)).map(|(bytes, ct)| (Arc::new(bytes.to_vec()), ct))
        };
        return match found {
            Some((bytes, content_type)) => Response::new(200, (*bytes).clone())
                .with("Content-Type", content_type)
                .with("Cache-Control", NO_STORE)
                .with("Content-Security-Policy", fallback_sandbox_csp(app_origins)),
            None => Response::error(404, app_origins),
        };
    }

    if let Some((bytes, content_type)) = lazy_sibling(name, RUNTIME_VERSION, None) {
        return Response::new(200, bytes.to_vec())
            .with("Content-Type", content_type)
            .with("Cache-Control", IMMUTABLE)
            .with("Content-Security-Policy", fallback_sandbox_csp(app_origins));
    }

    let assets: [(String, &[u8], &str); 3] = [
        (
            format!("runtime.{RUNTIME_VERSION}.js"),
            RUNTIME_JS,
            "text/javascript; charset=utf-8",
        ),
        (
            format!("kit.{RUNTIME_VERSION}.js"),
            KIT_JS,
            "text/javascript; charset=utf-8",
        ),
        (
            format!("kit.{RUNTIME_VERSION}.css"),
            KIT_CSS,
            "text/css; charset=utf-8",
        ),
    ];
    match assets.into_iter().find(|(file, _, _)| file == name) {
        Some((_, bytes, content_type)) => Response::new(200, bytes.to_vec())
            .with("Content-Type", content_type)
            .with("Cache-Control", IMMUTABLE)
            .with("Content-Security-Policy", fallback_sandbox_csp(app_origins)),
        None => Response::error(404, app_origins),
    }
}

/// One page of an open student file as an image. The stored bytes are never served as they are,
/// and a renderer's output goes out only as a raster image type.
fn attachment_page(context: &Context, token: &str, page: &str) -> Response {
    let origins = &context.app_origins;
    let missing = || Response::error(404, origins);
    let (Some(shown), Some(render)) = (
        context.registry.resolve_attachment(token),
        context.registry.page_renderer(),
    ) else {
        return missing();
    };
    let Some(page) = page.parse::<u32>().ok().filter(|p| *p > 0) else {
        return missing();
    };
    let store = context.store.get();
    let Some(image) = context.registry.render_page(&shown.blob_id, page, || {
        let blob = store
            .read_attachment(&shown.blob_id, &shown.filename)
            .ok()?;
        render(&shown.filename, &blob.bytes, page)
    }) else {
        return missing();
    };
    let Some(content_type) = protocol::constants::files::sniff_image_mime(&image) else {
        return missing();
    };
    Response::new(200, image.to_vec())
        .with("Content-Type", content_type)
        .with("Cache-Control", "private, max-age=3600")
        .with("Content-Security-Policy", fallback_sandbox_csp(origins))
}

fn explainer_file(
    request: &Request,
    context: &Context,
    host: &str,
    showing: Showing,
    rel_path: &str,
) -> Response {
    let origins = &context.app_origins;
    let blob = match context.store.get().read_explainer_file(
        &showing.explainer_id,
        showing.version,
        rel_path,
    ) {
        Ok(blob) => blob,
        Err(e) => {
            let status = match e {
                ContentError::NotFound(_) => 404,
                ContentError::BadPath(_) => 400,
                ContentError::Forbidden(_) => 403,
                other => {
                    tracing::warn!(error = %other, "could not read an explainer file");
                    500
                }
            };
            return Response::error(status, origins);
        }
    };
    if blob.content_type.starts_with("text/html") {
        html_page(context, host, showing, &blob)
    } else {
        asset_file(request, origins, blob)
    }
}

fn html_page(context: &Context, host: &str, showing: Showing, blob: &StoredBlob) -> Response {
    // The origin the browser actually used, so CSP and injected URLs match the document.
    let content_origin = format!("http://{host}");
    let locale = context.registry.locale();
    let bootstrap = IframeBootstrap {
        protocol: PROTOCOL_VERSION,
        app_origins: context.app_origins.clone(),
        explainer_id: showing.explainer_id,
        slug: showing.slug,
        version: showing.version,
        theme: showing.theme,
        skin: showing.skin,
        state: showing.state,
        store: showing.store,
        locale: Some(locale.code.to_string()),
        dir: Some(locale.dir().to_string()),
    };
    let hot = read_runtime_override(&context.runtime_override);
    let active_version = hot
        .as_ref()
        .map_or_else(|| RUNTIME_VERSION.to_string(), |ov| ov.version.clone());
    let mut tags = build_bootstrap_tags(&bootstrap, &active_version, &content_origin);
    if !active_sibling(hot.as_ref(), "stage.js").is_empty() && needs_stage_bundle(&String::from_utf8_lossy(&blob.bytes)) {
        let origin = protocol::escape::escape_html(&content_origin);
        let safe_ver = sanitize_runtime_version(&active_version);
        let base = format!("{origin}{}", brand::RUNTIME_PATH_PREFIX);
        if !active_sibling(hot.as_ref(), "stage.css").is_empty() {
            tags.push_str(&format!("<link rel=\"stylesheet\" href=\"{base}/stage.{safe_ver}.css\">"));
        }
        tags.push_str(&format!("<script defer src=\"{base}/stage.{safe_ver}.js\"></script>"));
    }
    Response::new(200, inject_html_bytes(&blob.bytes, &tags))
        .with("Content-Type", "text/html; charset=utf-8")
        .with("Cache-Control", NO_STORE)
        .with("Accept-Ranges", "none")
        .with(
            "Content-Security-Policy",
            page_csp(&content_origin, &context.app_origins),
        )
}

fn needs_stage_bundle(html: &str) -> bool {
    protocol::markup::contains_start_tag(html, "didactum-stage")
        || protocol::markup::contains_start_tag(html, "didactum-kinetic")
        || protocol::markup::contains_start_tag(html, "didactum-stack")
        || protocol::markup::contains_start_tag(html, "didactum-motion")
        || protocol::markup::contains_start_tag(html, "didactum-scene3d")
}

fn asset_file(request: &Request, app_origins: &[String], blob: StoredBlob) -> Response {
    let etag = format!("\"{}\"", blob.sha256);
    // Range applies to GET only.
    let range = request.header("range").filter(|_| request.method == "GET");
    let outcome = evaluate_range(
        blob.byte_size,
        range,
        request.header("if-range"),
        &etag,
        false,
    );
    let response = match outcome {
        RangeOutcome::Full { .. } => Response::new(200, blob.bytes),
        RangeOutcome::Partial {
            start,
            end,
            content_range,
            ..
        } => Response::new(206, blob.bytes[start as usize..=end as usize].to_vec())
            .with("Content-Range", content_range),
        RangeOutcome::Unsatisfiable { content_range, .. } => {
            Response::new(416, Vec::new()).with("Content-Range", content_range)
        }
    };
    response
        .with("Content-Type", blob.content_type)
        .with("Cache-Control", NO_STORE)
        .with("Accept-Ranges", "bytes")
        .with("ETag", etag)
        // The sandboxed page has an opaque origin; without this its own fonts and
        // module scripts fail the CORS check.
        .with("Access-Control-Allow-Origin", "null")
        .with("Content-Security-Policy", fallback_sandbox_csp(app_origins))
}

#[cfg(test)]
mod tests {
    use super::needs_stage_bundle;

    #[test]
    fn injects_stage_bundle_for_stage_kinetic_and_stack_tags() {
        assert!(needs_stage_bundle("<didactum-stage></didactum-stage>"));
        assert!(needs_stage_bundle("<didactum-kinetic><script type=\"application/json\">{}</script></didactum-kinetic>"));
        assert!(needs_stage_bundle("<didactum-stack data-x=\"1\"></didactum-stack>"));
        assert!(needs_stage_bundle("<didactum-motion></didactum-motion>"));
        assert!(needs_stage_bundle("<didactum-scene3d></didactum-scene3d>"));
        assert!(!needs_stage_bundle("<didactum-quiz></didactum-quiz>"));
        assert!(!needs_stage_bundle("<p>didactum-kinetic mentioned in prose</p>"));
    }
}
