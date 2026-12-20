use std::sync::Arc;
use std::time::Duration;

use content::{BlobStore, ContentServerHandle};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}

/// Sends raw bytes and reads to EOF. Every response must carry the baseline headers.
async fn raw(port: u16, request: &[u8]) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request).await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut out))
        .await
        .expect("response in time")
        .unwrap();
    let split = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("header terminator");
    let head = String::from_utf8(out[..split].to_vec()).unwrap();
    let reply = Reply {
        status: head[9..12].parse().unwrap(),
        body: out[split + 4..].to_vec(),
        head,
    };
    assert_eq!(reply.header("set-cookie"), None, "{}", reply.head);
    assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(reply.header("referrer-policy"), Some("no-referrer"));
    assert!(reply.header("content-security-policy").is_some());
    reply
}

async fn send(port: u16, method: &str, path: &str, extra: &str) -> Reply {
    let request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}\r\n");
    raw(port, request.as_bytes()).await
}

async fn get(port: u16, path: &str) -> Reply {
    send(port, "GET", path, "").await
}

async fn start() -> (tempfile::TempDir, ContentServerHandle) {
    let tmp = tempfile::tempdir().unwrap();
    let store = BlobStore::open(tmp.path().join("store"))
        .unwrap()
        .with_keep_free(0);
    let file = |p: &str, b: &[u8]| (p.to_string(), b.to_vec());
    store
        .write_explainer_files(
            "exp1",
            2,
            &[
                file(
                    "index.html",
                    b"<!doctype html><html><head><title>t</title></head><body>hi</body></html>",
                ),
                file("media/clip one.bin", b"0123456789"),
            ],
        )
        .unwrap();
    let handle = ContentServerHandle::spawn(Arc::new(store), vec!["tauri://localhost".to_string()])
        .await
        .unwrap();
    (tmp, handle)
}

#[tokio::test]
async fn rejects_bad_requests_before_touching_content() {
    let (_tmp, server) = start().await;
    let port = server.port;

    assert_eq!(raw(port, b"nonsense\r\n\r\n").await.status, 400);
    assert_eq!(raw(port, b"GET / HTTP/1.1\nHost: x\n\n").await.status, 400);
    assert_eq!(raw(port, b"GET / HTTP/1.1\r\n\r\n").await.status, 400);

    let post = send(port, "POST", "/", "Content-Length: 3\r\n").await;
    assert_eq!(post.status, 405);
    assert_eq!(post.header("allow"), Some("GET, HEAD"));

    for host in [
        "evil.example",
        "127.0.0.1",
        "127.0.0.1:1",
        "localhost.evil:80",
    ] {
        let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(raw(port, request.as_bytes()).await.status, 421, "{host}");
    }
    let two = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: evil\r\n\r\n");
    assert_eq!(raw(port, two.as_bytes()).await.status, 400);

    let big = format!("X-Big: {}\r\n", "a".repeat(20 * 1024));
    assert_eq!(send(port, "GET", "/", &big).await.status, 431);
    let many: String = (0..100).map(|i| format!("X-{i}: 1\r\n")).collect();
    assert_eq!(send(port, "GET", "/", &many).await.status, 431);
}

#[tokio::test]
async fn serves_a_showing_with_bootstrap_and_offline_csp() {
    let (_tmp, mut server) = start().await;
    let port = server.port;
    let showing = server.registry.issue(
        "exp1",
        "waves",
        2,
        "dark",
        "modern",
        json!({ "x": "</script>" }),
        json!({ "step": 3 }),
    );
    let base = format!("/s/{}/v/2", showing.token);
    assert_eq!(
        server.showing_url(&showing),
        format!("{}{base}/", server.origin)
    );

    let redirect = get(port, &format!("{base}?a=1")).await;
    assert_eq!(redirect.status, 303);
    assert_eq!(redirect.header("location"), Some(&*format!("{base}/?a=1")));

    let page = get(port, &format!("{base}/")).await;
    assert_eq!(page.status, 200);
    assert_eq!(page.header("cache-control"), Some("no-store"));
    let csp = page.header("content-security-policy").unwrap();
    assert_eq!(
        csp,
        protocol::validation::page_csp(&server.origin, &["tauri://localhost".to_string()])
    );
    let html = String::from_utf8(page.body.clone()).unwrap();
    let version = content::runtime_version();
    assert!(
        html.contains("<head><script>window.__DIDACTUM__={"),
        "{html}"
    );
    for needle in [
        "\"protocol\":2",
        "\"appOrigins\":[\"tauri://localhost\"]",
        "\"explainerId\":\"exp1\"",
        "\"store\":{\"step\":3}",
        "\\u003c/script>",
    ] {
        assert!(html.contains(needle), "{needle}");
    }
    // English until the learner picks a language; the next load boots with theirs.
    assert!(html.contains("\"locale\":\"en\",\"dir\":\"ltr\""), "{html}");
    server.registry.set_locale("Arabic");
    let arabic = String::from_utf8(get(port, &format!("{base}/")).await.body).unwrap();
    assert!(
        arabic.contains("\"locale\":\"ar\",\"dir\":\"rtl\""),
        "{arabic}"
    );
    for path in [
        format!("/__didactum/kit.{version}.css"),
        format!("/__didactum/runtime.{version}.js"),
        format!("/__didactum/kit.{version}.js"),
    ] {
        assert!(html.contains(&format!("{}{path}", server.origin)));
        let asset = get(port, &path).await;
        assert_eq!(asset.status, 200);
        assert_eq!(
            asset.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert!(!asset.body.is_empty());
    }
    assert_eq!(get(port, "/__didactum/runtime.0000.js").await.status, 404);

    // Under `localhost` the policy names the origin the browser used.
    let request = format!("GET {base}/index.html HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n");
    let local = raw(port, request.as_bytes()).await;
    assert!(local
        .header("content-security-policy")
        .unwrap()
        .contains(&format!("script-src http://localhost:{port}")));

    let head = send(port, "HEAD", &format!("{base}/"), "").await;
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(head.header("content-length"), page.header("content-length"));

    // A new version moves the token with it; revoking kills it.
    assert!(server.registry.update_bootstrap(
        &showing.token,
        3,
        "light",
        "minimalist",
        json!({}),
        json!({})
    ));
    assert_eq!(get(port, &format!("{base}/")).await.status, 404);
    server.registry.update_bootstrap(
        &showing.token,
        2,
        "light",
        "minimalist",
        json!({}),
        json!({}),
    );
    assert_eq!(get(port, &format!("{base}/")).await.status, 200);
    assert_eq!(server.registry.revoke_explainer("exp1"), 1);
    assert_eq!(get(port, &format!("{base}/")).await.status, 404);

    server.shutdown().await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn serves_ranges_and_blocks_traversal() {
    let (tmp, server) = start().await;
    let port = server.port;
    let showing =
        server
            .registry
            .issue("exp1", "waves", 2, "dark", "classic", json!({}), json!({}));
    let base = format!("/s/{}/v/2", showing.token);
    let clip = format!("{base}/media/clip%20one.bin");

    let full = get(port, &clip).await;
    assert_eq!(
        (full.status, full.body.as_slice()),
        (200, &b"0123456789"[..])
    );
    assert_eq!(full.header("accept-ranges"), Some("bytes"));
    assert!(full
        .header("content-security-policy")
        .unwrap()
        .contains("sandbox;"));
    let etag = full.header("etag").unwrap().to_string();

    let part = send(port, "GET", &clip, "Range: bytes=2-4\r\n").await;
    assert_eq!((part.status, part.body.as_slice()), (206, &b"234"[..]));
    assert_eq!(part.header("content-range"), Some("bytes 2-4/10"));

    let fresh = format!("Range: bytes=-2\r\nIf-Range: {etag}\r\n");
    assert_eq!(send(port, "GET", &clip, &fresh).await.body, b"89");
    let stale = "Range: bytes=-2\r\nIf-Range: \"other\"\r\n";
    assert_eq!(send(port, "GET", &clip, stale).await.status, 200);

    let past = send(port, "GET", &clip, "Range: bytes=50-\r\n").await;
    assert_eq!(past.status, 416);
    assert_eq!(past.header("content-range"), Some("bytes */10"));

    std::fs::write(tmp.path().join("store/secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(
        tmp.path().join("store/secret.txt"),
        tmp.path().join("store/explainers/exp1/v2/link.txt"),
    )
    .unwrap();
    assert_eq!(get(port, &format!("{base}/link.txt")).await.status, 403);

    for tail in [
        "../../../secret.txt",
        "%2e%2e/%2e%2e/secret.txt",
        "..%2f..%2fsecret.txt",
        "media//clip",
        "a%00b",
        "bad%zz",
    ] {
        let reply = get(port, &format!("{base}/{tail}")).await;
        assert_eq!(reply.status, 400, "{tail}");
    }
    assert_eq!(get(port, &format!("{base}/nope.txt")).await.status, 404);
    assert_eq!(get(port, &format!("{base}/media/")).await.status, 404);
    assert_eq!(get(port, "/s/not-a-token/v/2/").await.status, 404);
}

#[tokio::test]
async fn an_open_file_serves_page_images_only_by_its_token() {
    let tmp = tempfile::tempdir().unwrap();
    let store = BlobStore::open(tmp.path().join("store"))
        .unwrap()
        .with_keep_free(0);
    store
        .write_attachment("blob1", "page.svg", b"<svg onload=alert(1)>")
        .unwrap();
    let mut server = ContentServerHandle::spawn(Arc::new(store), Vec::new())
        .await
        .unwrap();
    let port = server.port;
    // Page 1 renders to a JPEG; page 2 hands the stored bytes straight back.
    server
        .registry
        .set_page_renderer(Arc::new(|_: &str, bytes: &[u8], page: u32| match page {
            1 => Some(vec![0xFF, 0xD8, 0xFF, 0xD9]),
            2 => Some(bytes.to_vec()),
            _ => None,
        }));
    let token = server
        .registry
        .issue_attachment("blob1", "page.svg", vec![String::new()])
        .token;

    let page = get(port, &format!("/a/{token}/p/1")).await;
    assert_eq!(
        (page.status, page.header("content-type")),
        (200, Some("image/jpeg"))
    );
    assert_eq!(
        get(port, &format!("/a/{token}/p/2")).await.status,
        404,
        "never a non-raster body"
    );
    assert_eq!(get(port, &format!("/a/{token}/p/0")).await.status, 404);
    assert_eq!(get(port, "/a/guess/p/1").await.status, 404);

    server.registry.revoke_all();
    assert_eq!(get(port, &format!("/a/{token}/p/1")).await.status, 404);
    server.shutdown().await;
}

#[test]
fn a_page_renders_once_however_often_it_is_asked_for() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let registry = content::ShowingRegistry::new();
    let renders = AtomicUsize::new(0);
    let render = || {
        renders.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(50));
        Some(vec![0xFF, 0xD8, 0xFF, 0xD9])
    };
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| assert!(registry.render_page("blob", 3, render).is_some()));
        }
    });
    assert!(registry
        .render_page("blob", 3, || panic!("cached"))
        .is_some());
    assert_eq!(renders.load(Ordering::SeqCst), 1);
    assert!(
        registry.render_page("blob", 4, || None).is_none(),
        "a failed render is not kept"
    );
}
