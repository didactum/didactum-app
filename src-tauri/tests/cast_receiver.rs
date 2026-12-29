use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Once};
use std::time::Duration;

use didactum_desktop_lib::cast::{
    build_bonjour_registration_specs, compute_frame_signature, frames_visually_changed,
    hamming_distance, is_local_lan_peer, render_qr_svg, select_diverse_snapshots, tile_max_delta,
    AirPlayTrustPolicy, CastReceiver, CastSnapshot, DeckState, AIRPLAY_HONEST_FEATURES_MASK,
    AIRPLAY_SCREEN_MIRRORING_BIT, CHANGE_THRESHOLD_BITS, DEFAULT_DECK_MAX_SNAPSHOTS, ENV_CAST_BIND,
    ENV_CAST_NO_DISCOVERY, MAX_CAST_SNAPSHOTS, TILE_CHANGE_THRESHOLD,
};
use didactum_desktop_lib::commands::{dispatch_command, prepare_cast_deck_context};
use didactum_desktop_lib::state::{AppEvent, AppState, AppStateConfig};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

static TEST_ENV_INIT: Once = Once::new();

fn init_test_env() {
    TEST_ENV_INIT.call_once(|| {
        std::env::set_var(ENV_CAST_BIND, "127.0.0.1:0");
        std::env::set_var(ENV_CAST_NO_DISCOVERY, "1");
    });
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("didactum-cast-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Builds a valid 32x32 RGBA PNG with a deterministic pattern seeded by `seed`, then normalizes
/// to a real JPEG on macOS (or returns the valid PNG off macOS).
fn make_slide_jpeg(seed: u8) -> Vec<u8> {
    let width = 32u32;
    let height = 32u32;
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);
    push_png_chunk(&mut png, b"IHDR", &ihdr);

    let mut raw = Vec::with_capacity((height as usize) * (1 + (width as usize) * 4));
    for y in 0..height {
        raw.push(0); // filter type 0
        for x in 0..width {
            let stripe = ((x.wrapping_mul(u32::from(seed) + 3) ^ y.wrapping_mul(u32::from(seed) + 7))
                + u32::from(seed) * 19) as u8;
            let r = stripe.wrapping_add(seed.wrapping_mul(17));
            let g = (x as u8).wrapping_mul(7).wrapping_add(seed.wrapping_mul(31));
            let b = (y as u8).wrapping_mul(9).wrapping_add(seed.wrapping_mul(53));
            raw.extend_from_slice(&[r, g, b, 255]);
        }
    }

    let mut zlib = Vec::with_capacity(raw.len() + 16);
    zlib.push(0x78);
    zlib.push(0x01);
    zlib.push(0x01); // final stored DEFLATE block
    let len = raw.len() as u16;
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);

    tutor::normalize_image_to_jpeg(&png, 256).unwrap_or(png)
}

async fn http_request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to cast server");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write head");
    if !body.is_empty() {
        stream.write_all(body).await.expect("write body");
    }
    stream.flush().await.expect("flush");

    let mut resp = Vec::new();
    let mut tmp = [0u8; 4096];
    let split = loop {
        if let Some(pos) = resp.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await.expect("read response headers");
        assert!(n > 0, "unexpected EOF waiting for HTTP response headers");
        resp.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&resp[..split]).into_owned();
    let status_code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("HTTP status code");
    let content_len = head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| v.trim().parse::<usize>().ok())
            .flatten()
    });
    let mut body = resp[split + 4..].to_vec();
    if let Some(expected) = content_len {
        while body.len() < expected {
            let n = stream.read(&mut tmp).await.expect("read response body");
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(expected);
    } else {
        while let Ok(n) = stream.read(&mut tmp).await {
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
    }
    (status_code, head, body)
}

#[tokio::test]
async fn web_cast_pin_auth_self_contained_html_airplay_and_dial_work() {
    init_test_env();
    let dir = temp_dir("protocols");
    let (tx, _rx) = tokio::sync::broadcast::channel(64);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx));

    // OFF by default.
    assert!(!receiver.status().running);

    let status = receiver.start(None).await.expect("start cast receiver");
    assert!(status.running);
    let port = status.port.expect("ephemeral port assigned");
    let pin = status.pin.clone().expect("6-digit PIN generated");
    assert_eq!(pin.len(), 6);
    assert!(pin.chars().all(|c| c.is_ascii_digit()));

    // QR SVG is valid inline SVG markup.
    let qr_svg = status.qr_svg.as_deref().expect("QR SVG generated");
    assert!(qr_svg.starts_with("<svg "));
    assert!(qr_svg.ends_with("</svg>"));
    assert!(qr_svg.contains("<path "));
    let standalone_qr = render_qr_svg("http://127.0.0.1:43210/cast?pin=654321");
    assert!(standalone_qr.starts_with("<svg ") && standalone_qr.ends_with("</svg>"));

    // GET /cast returns self-contained HTML with zero external URLs.
    let (code, head, body) = http_request(port, "GET", "/cast", &[], &[]).await;
    assert_eq!(code, 200);
    assert!(head.to_ascii_lowercase().contains("text/html"));
    let html = String::from_utf8(body).expect("UTF-8 HTML");
    assert!(html.contains("Didactum Cast"));
    assert!(!html.contains("http://"), "cast_web.html must contain zero external http:// URLs");
    assert!(!html.contains("https://"), "cast_web.html must contain zero external https:// URLs");

    // POST /api/cast/frame rejects missing or wrong PIN with 401.
    let frame1 = make_slide_jpeg(1);
    let (code, _, _) = http_request(
        port,
        "POST",
        "/api/cast/frame",
        &[("Content-Type", "image/jpeg"), ("X-Cast-Pin", "000000")],
        &frame1,
    )
    .await;
    // Unless the random PIN happened to be 000000, use a guaranteed-wrong PIN.
    let wrong_pin = if pin == "000000" { "999999" } else { "000000" };
    if pin == "000000" {
        let (code2, _, _) = http_request(
            port,
            "POST",
            "/api/cast/frame",
            &[("Content-Type", "image/jpeg"), ("X-Cast-Pin", wrong_pin)],
            &frame1,
        )
        .await;
        assert_eq!(code2, 401);
    } else {
        assert_eq!(code, 401);
    }

    // POST /api/cast/frame accepts valid PIN with 200 and captures first snapshot.
    let (code, _, body) = http_request(
        port,
        "POST",
        "/api/cast/frame",
        &[
            ("Content-Type", "image/jpeg"),
            ("X-Cast-Pin", &pin),
            ("X-Cast-Device", "Teacher iPad"),
        ],
        &frame1,
    )
    .await;
    assert_eq!(code, 200);
    let resp_json: serde_json::Value = serde_json::from_slice(&body).expect("JSON response");
    assert_eq!(resp_json["ok"], true);
    assert_eq!(resp_json["capturedSnapshot"], true);
    assert_eq!(receiver.list_snapshots().len(), 1);
    assert_eq!(receiver.status().connected_device.as_deref(), Some("Teacher iPad"));

    // AirPlay: GET /server-info returns valid Apple plist XML.
    let (code, head, body) = http_request(port, "GET", "/server-info", &[], &[]).await;
    assert_eq!(code, 200);
    assert!(head.to_ascii_lowercase().contains("plist+xml"));
    let plist = String::from_utf8(body).expect("UTF-8 plist");
    assert!(plist.contains("<plist version=\"1.0\">"));
    assert!(plist.contains("<key>deviceid</key>"));

    // AirPlay: PUT /photo ingests a real JPEG frame and triggers snapshot capture.
    receiver.set_timing(Duration::from_secs(15), Duration::from_millis(0));
    let frame2 = make_slide_jpeg(42);
    let (code, _, _) = http_request(
        port,
        "PUT",
        "/photo",
        &[("Content-Type", "image/jpeg"), ("X-Apple-Device-ID", "iPhone-Lab")],
        &frame2,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(receiver.list_snapshots().len(), 2);

    // DIAL: GET /ssdp/device-desc.xml returns valid UPnP/DIAL XML + Application-URL header.
    let (code, head, body) = http_request(port, "GET", "/ssdp/device-desc.xml", &[], &[]).await;
    assert_eq!(code, 200);
    assert!(head.to_ascii_lowercase().contains("application-url: http://127.0.0.1:"));
    let desc_xml = String::from_utf8(body).expect("UTF-8 XML");
    assert!(desc_xml.contains("urn:schemas-upnp-org:device-1-0"));
    assert!(desc_xml.contains("<friendlyName>Didactum "));

    // DIAL: GET /apps/Didactum returns valid DIAL service status XML.
    let (code, _, body) = http_request(port, "GET", "/apps/Didactum", &[], &[]).await;
    assert_eq!(code, 200);
    let app_xml = String::from_utf8(body).expect("UTF-8 XML");
    assert!(app_xml.contains("urn:dial-multiscreen-org:schemas:dial"));
    assert!(app_xml.contains("<state>running</state>"));

    let stopped = receiver.stop().await;
    assert!(!stopped.running);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn perceptual_dedup_periodic_capture_and_24_frame_ring_buffer_pruning() {
    init_test_env();
    let dir = temp_dir("ring");
    let snap_dir = dir.join("cast_snapshots");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(snap_dir.clone(), tx));
    // Short periodic interval (80ms) and zero change cooldown so the test runs fast and deterministically.
    receiver.set_timing(Duration::from_millis(80), Duration::from_millis(0));

    let slide_a = make_slide_jpeg(10);
    let slide_b = make_slide_jpeg(99);

    // 1. First frame captures immediately.
    let ev1 = receiver
        .ingest_frame("MacBook", Some("image/jpeg"), slide_a.clone())
        .expect("first frame");
    assert!(ev1.captured_new_snapshot);
    assert_eq!(ev1.captured_count, 1);

    // 2. Identical frame within periodic interval is deduplicated.
    let ev2 = receiver
        .ingest_frame("MacBook", Some("image/jpeg"), slide_a.clone())
        .expect("identical frame");
    assert!(!ev2.captured_new_snapshot, "identical frame should be deduplicated");
    assert_eq!(ev2.captured_count, 1);

    // 3. Visually distinct frame captures immediately.
    let ev3 = receiver
        .ingest_frame("MacBook", Some("image/jpeg"), slide_b.clone())
        .expect("distinct frame");
    assert!(ev3.captured_new_snapshot, "distinct slide should capture immediately");
    assert_eq!(ev3.captured_count, 2);

    // 4. Waiting past periodic interval captures even an identical frame.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let ev4 = receiver
        .ingest_frame("MacBook", Some("image/jpeg"), slide_b.clone())
        .expect("periodic frame");
    assert!(ev4.captured_new_snapshot, "periodic interval should trigger capture");
    assert_eq!(ev4.captured_count, 3);

    // 5. Ingest 28 more distinct slides -> ring buffer stays bounded at 24 and prunes oldest on disk.
    let first_snap_path = PathBuf::from(&receiver.list_snapshots()[0].path);
    assert!(first_snap_path.exists());

    for seed in 120u8..148u8 {
        let img = make_slide_jpeg(seed);
        receiver
            .ingest_frame("MacBook", Some("image/jpeg"), img)
            .expect("ring slide");
    }

    let snaps = receiver.list_snapshots();
    assert_eq!(snaps.len(), MAX_CAST_SNAPSHOTS);
    assert!(
        !first_snap_path.exists(),
        "oldest evicted snapshot file should be removed from disk"
    );
    let disk_count = std::fs::read_dir(&snap_dir)
        .expect("read snapshot dir")
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file())
        .count();
    assert_eq!(disk_count, MAX_CAST_SNAPSHOTS);

    // Teacher Sight selects 1 latest snapshot for general prompts, 2 for slide-oriented prompts.
    let (_, total, single) = receiver
        .sight_snapshots_for_turn(false)
        .expect("sight snapshots available");
    assert_eq!(total, MAX_CAST_SNAPSHOTS);
    assert_eq!(single.len(), 1);
    let (_, _, multi) = receiver
        .sight_snapshots_for_turn(true)
        .expect("multi-slide sight snapshots available");
    assert_eq!(multi.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn tauri_dispatch_commands_and_kiosk_exam_permission_work() {
    init_test_env();
    let dir = temp_dir("dispatch");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: None,
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init AppState"),
    );

    let initial = dispatch_command(&state, "cast_status", json!({}))
        .await
        .expect("cast_status");
    assert_eq!(initial["running"], false);

    let started = dispatch_command(&state, "cast_start", json!({}))
        .await
        .expect("cast_start");
    assert_eq!(started["running"], true);

    let updated = dispatch_command(
        &state,
        "cast_set_sight_enabled",
        json!({ "enabled": true, "captureIntervalSecs": 10 }),
    )
    .await
    .expect("cast_set_sight_enabled");
    assert_eq!(updated["sightEnabled"], true);
    assert_eq!(updated["captureIntervalSecs"], 10);

    // Ingest a frame, then verify cast_latest_frame, cast_capture_now, cast_list_snapshots, cast_get_snapshot, cast_clear_snapshots.
    let img = make_slide_jpeg(7);
    state
        .cast
        .ingest_frame("Chromebook", Some("image/jpeg"), img)
        .expect("ingest frame");

    let latest = dispatch_command(&state, "cast_latest_frame", json!({}))
        .await
        .expect("cast_latest_frame");
    assert_eq!(latest["deviceName"], "Chromebook");
    assert!(!latest["dataBase64"].as_str().unwrap_or("").is_empty());

    let forced = dispatch_command(&state, "cast_capture_now", json!({}))
        .await
        .expect("cast_capture_now");
    let forced_id = forced["id"].as_str().expect("snapshot id").to_string();

    let fetched = dispatch_command(&state, "cast_get_snapshot", json!({ "id": forced_id }))
        .await
        .expect("cast_get_snapshot");
    assert!(!fetched["dataBase64"].as_str().unwrap_or("").is_empty());

    let cleared = dispatch_command(&state, "cast_clear_snapshots", json!({}))
        .await
        .expect("cast_clear_snapshots");
    assert_eq!(cleared["snapshotCount"], 0);

    let stopped = dispatch_command(&state, "cast_stop", json!({}))
        .await
        .expect("cast_stop");
    assert_eq!(stopped["running"], false);

    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

fn make_study_page_png(width: u32, height: u32, with_corner_stroke: bool) -> Vec<u8> {
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);
    push_png_chunk(&mut png, b"IHDR", &ihdr);

    let mut raw = Vec::with_capacity((height as usize) * (1 + (width as usize) * 4));
    for y in 0..height {
        raw.push(0); // filter type 0
        for x in 0..width {
            // Warm paper background with structured printed headings/lines + subtle diagram shading.
            let mut r = 246u8;
            let mut g = 244u8;
            let mut b = 238u8;

            // Header bar and simulated text lines across upper two-thirds.
            let is_heading = (16..28).contains(&y) && (20..180).contains(&x);
            let is_text_line = (48..164).contains(&y)
                && (y % 20) < 5
                && (24..220).contains(&x)
                && ((x / 12 + y / 20) % 5 != 0);
            let is_diagram_box = (80..150).contains(&y)
                && (150..228).contains(&x)
                && (!(84..=145).contains(&y) || !(154..=223).contains(&x) || (x + y) % 19 == 0);
            if is_heading || is_text_line || is_diagram_box {
                r = 34;
                g = 42;
                b = 52;
            }

            // Localized Apple Pencil handwriting mark strictly in the bottom-right 1/16 tile.
            if with_corner_stroke && (196..250).contains(&y) && (196..250).contains(&x) {
                let dx = x - 196;
                let dy = y - 196;
                let on_stroke = dx.abs_diff(dy) <= 6
                    || dx.abs_diff(53u32.saturating_sub(dy)) <= 6
                    || (20..34).contains(&dy);
                if on_stroke {
                    r = 14;
                    g = 18;
                    b = 28;
                }
            }

            raw.extend_from_slice(&[r, g, b, 255]);
        }
    }

    // Store raw scanlines across valid <=65535-byte uncompressed DEFLATE blocks.
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(60_000);
        let is_final = offset + chunk_len >= raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

#[cfg(target_os = "macos")]
fn encode_png_to_jpeg_quality(png: &[u8], quality: u8, dir: &std::path::Path, tag: &str) -> Vec<u8> {
    let src = dir.join(format!("{tag}.png"));
    let dst = dir.join(format!("{tag}-q{quality}.jpg"));
    std::fs::write(&src, png).expect("write temp png");
    let status = std::process::Command::new("/usr/bin/sips")
        .args([
            "-s",
            "format",
            "jpeg",
            "-s",
            "formatOptions",
            &quality.to_string(),
        ])
        .arg(&src)
        .arg("--out")
        .arg(&dst)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run sips");
    assert!(status.success(), "sips jpeg encode q={quality} failed");
    std::fs::read(&dst).expect("read encoded jpeg")
}

async fn read_one_http_response<S: AsyncReadExt + Unpin>(
    stream: &mut S,
    buf: &mut Vec<u8>,
) -> (u16, String, Vec<u8>) {
    let mut tmp = [0u8; 4096];
    let split = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = timeout(Duration::from_secs(5), stream.read(&mut tmp))
            .await
            .expect("header read timeout")
            .expect("header read io");
        assert!(n > 0, "unexpected EOF waiting for HTTP response headers");
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..split]).into_owned();
    let status_code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("HTTP status code");
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    buf.drain(..split + 4);
    while buf.len() < content_len {
        let n = timeout(Duration::from_secs(5), stream.read(&mut tmp))
            .await
            .expect("body read timeout")
            .expect("body read io");
        assert!(n > 0, "unexpected EOF waiting for HTTP response body");
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = buf.drain(..content_len).collect();
    (status_code, head, body)
}

#[tokio::test]
async fn dual_http_and_tls_peek_succeed_on_exact_same_port_with_keepalive() {
    init_test_env();
    let dir = temp_dir("dual-tls-peek");
    let tls_dir = dir.join("cast_tls");
    let (tx, _rx) = tokio::sync::broadcast::channel(64);
    let receiver = Arc::new(CastReceiver::with_tls_dir(
        dir.join("cast_snapshots"),
        tls_dir.clone(),
        tx,
    ));

    let status = receiver.start(None).await.expect("start cast receiver");
    let port = status.port.expect("bound port");
    let pin = status.pin.clone().expect("6-digit pin");
    assert!(
        status.url.as_deref().is_some_and(|u| u.starts_with(&format!("http://127.0.0.1:{port}/cast"))),
        "plain HTTP url exposed: {:?}",
        status.url
    );
    assert!(
        status.https_url.as_deref().is_some_and(|u| u.starts_with(&format!("https://127.0.0.1:{port}/cast"))),
        "HTTPS url exposed on exact same port: {:?}",
        status.https_url
    );
    let cert_der = receiver
        .tls_cert_der()
        .expect("self-signed ECDSA P-256 cert DER minted");
    assert!(tls_dir.join("cert.der").is_file());
    assert!(tls_dir.join("key.der").is_file());

    // 1. Plain HTTP with HTTP/1.1 Keep-Alive (two sequential requests on ONE TcpStream).
    {
        let mut plain = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect plain HTTP");
        let mut buf = Vec::new();

        let req1 = format!(
            "GET /api/cast/info HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\n"
        );
        plain.write_all(req1.as_bytes()).await.expect("write req1");
        let (code1, _, body1) = read_one_http_response(&mut plain, &mut buf).await;
        assert_eq!(code1, 200);
        let info: serde_json::Value = serde_json::from_slice(&body1).expect("info json");
        assert_eq!(info["httpsAvailable"], true);

        let req2 = format!(
            "GET /cast HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\n"
        );
        plain.write_all(req2.as_bytes()).await.expect("write req2");
        let (code2, _, body2) = read_one_http_response(&mut plain, &mut buf).await;
        assert_eq!(code2, 200);
        let html = String::from_utf8(body2).expect("html utf8");
        assert!(html.contains("Enable Live Screen &amp; Camera (HTTPS)"));
        assert!(html.contains("capture=\"environment\""));
    }

    // 2. Real TLS handshake (0x16 peek) on the EXACT SAME bound port, verifying SAN IP:127.0.0.1
    //    and sending two sequential HTTPS Keep-Alive requests (GET info + POST frame).
    {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(cert_der.clone()))
            .expect("add self-signed cert to root store");
        let client_cfg = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(client_cfg));

        let tcp = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect TLS on same port");
        let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
        let mut tls = timeout(Duration::from_secs(5), connector.connect(server_name, tcp))
            .await
            .expect("TLS handshake timeout")
            .expect("TLS handshake must succeed on same port");

        let mut buf = Vec::new();
        let req1 = format!(
            "GET /api/cast/info HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\n"
        );
        tls.write_all(req1.as_bytes()).await.expect("write tls req1");
        tls.flush().await.expect("flush tls req1");
        let (code1, _, body1) = read_one_http_response(&mut tls, &mut buf).await;
        assert_eq!(code1, 200);
        let info: serde_json::Value = serde_json::from_slice(&body1).expect("tls info json");
        assert_eq!(info["running"], true);

        let frame = make_slide_jpeg(23);
        let req2 = format!(
            "POST /api/cast/frame HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Content-Type: image/jpeg\r\n\
             X-Cast-Pin: {pin}\r\n\
             X-Cast-Device: HTTPS iPad\r\n\
             Content-Length: {}\r\n\
             Connection: keep-alive\r\n\r\n",
            frame.len()
        );
        tls.write_all(req2.as_bytes()).await.expect("write tls req2 head");
        tls.write_all(&frame).await.expect("write tls req2 body");
        tls.flush().await.expect("flush tls req2");
        let (code2, _, body2) = read_one_http_response(&mut tls, &mut buf).await;
        assert_eq!(code2, 200);
        let frame_json: serde_json::Value = serde_json::from_slice(&body2).expect("frame json");
        assert_eq!(frame_json["ok"], true);
        assert_eq!(frame_json["frameSeq"], 1);
    }

    // 3. Restart on the same IP must reuse the persisted cert without re-minting.
    receiver.stop().await;
    receiver.start(None).await.expect("restart cast receiver");
    assert_eq!(
        receiver.tls_cert_der().as_deref(),
        Some(cert_der.as_slice()),
        "persisted TLS cert should be reused when LAN IP has not changed"
    );

    receiver.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}


async fn read_mjpeg_part(
    body: &mut hyper::body::Incoming,
    buf: &mut Vec<u8>,
) -> (String, Vec<u8>) {
    let boundary = b"--didactumframe\r\n";
    let read_more = async |body: &mut hyper::body::Incoming, buf: &mut Vec<u8>| {
        let frame = timeout(Duration::from_secs(5), body.frame())
            .await
            .expect("mjpeg frame timeout")
            .expect("unexpected EOF on MJPEG body stream")
            .expect("mjpeg body read error");
        if let Ok(data) = frame.into_data() {
            buf.extend_from_slice(&data);
        }
    };

    let part_start = loop {
        if let Some(pos) = buf.windows(boundary.len()).position(|w| w == boundary) {
            break pos + boundary.len();
        }
        read_more(body, buf).await;
    };
    buf.drain(..part_start);

    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        read_more(body, buf).await;
    };
    let part_headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_len = part_headers
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .expect("MJPEG part Content-Length");
    buf.drain(..header_end + 4);

    while buf.len() < content_len + 2 {
        read_more(body, buf).await;
    }
    let payload: Vec<u8> = buf.drain(..content_len).collect();
    assert_eq!(&buf[..2], b"\r\n", "MJPEG part trailing CRLF");
    buf.drain(..2);
    (part_headers, payload)
}

#[tokio::test]
async fn loopback_mjpeg_streams_live_frames_and_rejects_invalid_token_or_host() {
    init_test_env();
    let dir = temp_dir("loopback-mjpeg");
    let (tx, _rx) = tokio::sync::broadcast::channel(64);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx));
    receiver.set_timing(Duration::from_secs(15), Duration::from_millis(0));

    let status = receiver.start(None).await.expect("start cast receiver");
    let lan_port = status.port.expect("lan port");
    let loopback_base = status.loopback_base_url.expect("loopback base url");
    let stream_token = status.stream_token.expect("256-bit stream token");
    assert_eq!(stream_token.len(), 64, "256-bit hex capability token");
    let loopback_port: u16 = loopback_base
        .strip_prefix("http://127.0.0.1:")
        .expect("loopback URL prefix")
        .parse()
        .expect("loopback port");
    assert_ne!(loopback_port, lan_port, "dedicated loopback listener must be separate from LAN port");

    // 1. Invalid token is rejected with 401 Unauthorized.
    let (code, _, _) = http_request(
        loopback_port,
        "GET",
        "/loopback/not-the-valid-token/stream.mjpeg",
        &[],
        &[],
    )
    .await;
    assert_eq!(code, 401);

    // 2. Non-loopback Host header (DNS rebinding attempt) is rejected with 403 Forbidden even with valid token.
    {
        let mut s = TcpStream::connect(("127.0.0.1", loopback_port))
            .await
            .expect("connect loopback");
        let req = format!(
            "GET /loopback/{stream_token}/stream.mjpeg HTTP/1.1\r\nHost: evil.example:{loopback_port}\r\nConnection: close\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.expect("write rebind req");
        let mut buf = Vec::new();
        let (rebind_code, _, _) = read_one_http_response(&mut s, &mut buf).await;
        assert_eq!(rebind_code, 403);
    }

    // 3. Valid capability token streams live MJPEG multipart frames zero-copy.
    let tcp = TcpStream::connect(("127.0.0.1", loopback_port))
        .await
        .expect("connect mjpeg");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .expect("mjpeg http1 handshake");
    let conn_task = tokio::spawn(async move {
        let _ = conn.await;
    });
    let mjpeg_req = http::Request::builder()
        .method("GET")
        .uri(format!("/loopback/{stream_token}/stream.mjpeg"))
        .header("host", format!("127.0.0.1:{loopback_port}"))
        .body(Empty::<Bytes>::new())
        .expect("build mjpeg req");
    let resp = timeout(Duration::from_secs(5), sender.send_request(mjpeg_req))
        .await
        .expect("mjpeg response timeout")
        .expect("mjpeg response");
    assert_eq!(resp.status(), 200);
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.to_ascii_lowercase()
            .contains("multipart/x-mixed-replace; boundary=didactumframe"),
        "missing MJPEG boundary header: {ct}"
    );
    let mut mjpeg_body = resp.into_body();
    let mut mjpeg_buf = Vec::new();

    let frame1 = make_slide_jpeg(11);
    receiver
        .ingest_frame("Student iPad", Some("image/jpeg"), frame1.clone())
        .expect("ingest frame 1");
    let (h1, p1) = read_mjpeg_part(&mut mjpeg_body, &mut mjpeg_buf).await;
    assert!(h1.to_ascii_lowercase().contains("content-type: image/"));
    assert_eq!(p1, frame1, "MJPEG part 1 must deliver exact frame 1 bytes");

    let frame2 = make_slide_jpeg(77);
    receiver
        .ingest_frame("Student iPad", Some("image/jpeg"), frame2.clone())
        .expect("ingest frame 2");
    let (_h2, p2) = read_mjpeg_part(&mut mjpeg_body, &mut mjpeg_buf).await;
    assert_eq!(p2, frame2, "MJPEG part 2 must deliver exact frame 2 bytes");
    drop(mjpeg_body);
    drop(sender);
    conn_task.abort();

    // 4. Snapshot thumbnail endpoint serves persisted snapshot on valid token and rejects bad token.
    let snaps = receiver.list_snapshots();
    assert!(!snaps.is_empty());
    let snap_id = &snaps[0].id;

    let (bad_snap_code, _, _) = http_request(
        loopback_port,
        "GET",
        &format!("/loopback/badtoken/snap/{snap_id}"),
        &[],
        &[],
    )
    .await;
    assert_eq!(bad_snap_code, 401);

    let (snap_code, snap_head, snap_body) = http_request(
        loopback_port,
        "GET",
        &format!("/loopback/{stream_token}/snap/{snap_id}"),
        &[],
        &[],
    )
    .await;
    assert_eq!(snap_code, 200);
    assert!(
        snap_head
            .to_ascii_lowercase()
            .contains("cache-control: private, max-age=3600"),
        "unexpected snapshot cache header: {snap_head}"
    );
    assert_eq!(snap_body, frame1);

    receiver.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn trusted_device_token_survives_stop_start_authenticates_without_pin_and_reset_revokes_it() {
    init_test_env();
    let dir = temp_dir("trusted-devices");
    let snap_dir = dir.join("cast_snapshots");
    let tls_dir = dir.join("cast_tls");
    let (tx, _rx) = tokio::sync::broadcast::channel(64);

    let receiver = Arc::new(CastReceiver::with_tls_dir(
        snap_dir.clone(),
        tls_dir.clone(),
        tx.clone(),
    ));
    let status = receiver.start(None).await.expect("start cast receiver");
    let port = status.port.expect("port");
    let pin = status.pin.clone().expect("pin");
    assert_eq!(status.trusted_device_count, 0);

    // 1. Pair with the 6-digit PIN via POST /api/cast/verify -> returns persisted trustToken.
    let verify_body = json!({ "pin": pin, "deviceName": "Physics iPad" }).to_string();
    let (code, _, body) = http_request(
        port,
        "POST",
        "/api/cast/verify",
        &[("Content-Type", "application/json")],
        verify_body.as_bytes(),
    )
    .await;
    assert_eq!(code, 200);
    let verified: serde_json::Value = serde_json::from_slice(&body).expect("verify json");
    assert_eq!(verified["ok"], true);
    assert_eq!(verified["trusted"], true);
    let trust_token = verified["trustToken"]
        .as_str()
        .expect("trustToken returned")
        .to_string();
    assert_eq!(trust_token.len(), 64, "256-bit hex trust token");

    let trusted_path = dir.join("cast_trusted_devices.json");
    assert!(trusted_path.is_file(), "cast_trusted_devices.json must be persisted");
    let persisted_raw = std::fs::read_to_string(&trusted_path).expect("read trusted json");
    assert!(
        !persisted_raw.contains(&trust_token),
        "raw trust token must never be written plaintext to disk; only its SHA-256 hash"
    );
    assert!(persisted_raw.contains("Physics iPad"));
    assert_eq!(receiver.status().trusted_device_count, 1);

    // 2. Stop receiver and spin up a brand-new CastReceiver instance (simulating app restart / sleep).
    receiver.stop().await;
    let receiver2 = Arc::new(CastReceiver::with_tls_dir(
        snap_dir.clone(),
        tls_dir.clone(),
        tx.clone(),
    ));
    let status2 = receiver2.start(None).await.expect("restart receiver");
    let port2 = status2.port.expect("port2");
    assert_eq!(status2.trusted_device_count, 1, "trusted device survives restart");

    // 3. Reconnect with ONLY X-Cast-Token (ZERO PIN!) on /api/cast/verify and /api/cast/frame.
    let (re_code, _, re_body) = http_request(
        port2,
        "POST",
        "/api/cast/verify",
        &[("X-Cast-Token", &trust_token)],
        b"{}",
    )
    .await;
    assert_eq!(re_code, 200, "trust token must authenticate without PIN after restart");
    let re_json: serde_json::Value = serde_json::from_slice(&re_body).expect("re-verify json");
    assert_eq!(re_json["trusted"], true);
    assert_eq!(re_json["deviceName"], "Physics iPad");

    let frame = make_slide_jpeg(55);
    let (frame_code, _, _) = http_request(
        port2,
        "POST",
        "/api/cast/frame",
        &[
            ("Content-Type", "image/jpeg"),
            ("X-Cast-Token", &trust_token),
            ("X-Cast-Device", "Physics iPad"),
        ],
        &frame,
    )
    .await;
    assert_eq!(frame_code, 200, "trusted device posts frames without PIN");

    // 4. Reset Paired Devices revokes the token immediately and deletes the file.
    let reset_status = receiver2
        .reset_trusted_devices()
        .expect("reset trusted devices");
    assert_eq!(reset_status.trusted_device_count, 0);
    assert!(!trusted_path.exists(), "reset must remove cast_trusted_devices.json");

    let (revoked_verify, _, _) = http_request(
        port2,
        "POST",
        "/api/cast/verify",
        &[("X-Cast-Token", &trust_token)],
        b"{}",
    )
    .await;
    assert_eq!(revoked_verify, 401, "revoked trust token must fail /api/cast/verify");

    let (revoked_frame, _, _) = http_request(
        port2,
        "POST",
        "/api/cast/frame",
        &[
            ("Content-Type", "image/jpeg"),
            ("X-Cast-Token", &trust_token),
        ],
        &frame,
    )
    .await;
    assert_eq!(revoked_frame, 401, "revoked trust token must fail /api/cast/frame");

    receiver2.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn lan_ip_drift_auto_heals_urls_qr_tls_cert_and_emits_cast_status() {
    init_test_env();
    let dir = temp_dir("lan-ip-drift");
    let (tx, mut rx) = tokio::sync::broadcast::channel(64);
    let receiver = Arc::new(CastReceiver::with_tls_dir(
        dir.join("cast_snapshots"),
        dir.join("cast_tls"),
        tx,
    ));

    let initial = receiver.start(None).await.expect("start cast");
    let port = initial.port.expect("port");
    let pin = initial.pin.clone().expect("pin");
    let initial_qr = initial.qr_svg.clone().expect("initial qr");
    let initial_cert = receiver.tls_cert_der().expect("initial tls cert");
    assert_eq!(initial.lan_ip.as_deref(), Some("127.0.0.1"));

    // Drain startup event.
    while rx.try_recv().is_ok() {}

    // No-op when IP has not drifted.
    assert!(!receiver
        .apply_lan_ip_change("127.0.0.1".to_string())
        .await
        .expect("same ip no-op"));

    // Simulate network/Wi-Fi switch to a new IP (using loopback 127.0.0.2 to keep tests hermetic).
    assert!(receiver
        .apply_lan_ip_change("127.0.0.2".to_string())
        .await
        .expect("apply ip change"));

    let updated = receiver.status();
    assert_eq!(updated.lan_ip.as_deref(), Some("127.0.0.2"));
    assert_eq!(
        updated.url.as_deref(),
        Some(format!("http://127.0.0.2:{port}/cast?pin={pin}").as_str())
    );
    assert_eq!(
        updated.https_url.as_deref(),
        Some(format!("https://127.0.0.2:{port}/cast?pin={pin}").as_str())
    );
    assert_ne!(updated.qr_svg.as_deref(), Some(initial_qr.as_str()));
    assert_ne!(
        receiver.tls_cert_der().as_deref(),
        Some(initial_cert.as_slice()),
        "TLS cert must be re-minted with updated SAN IP"
    );

    let ev = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("status event timeout")
        .expect("status event");
    match ev {
        AppEvent::CastStatus(st) => {
            assert_eq!(st.lan_ip.as_deref(), Some("127.0.0.2"));
        }
        other => panic!("expected AppEvent::CastStatus, got {other:?}"),
    }

    receiver.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn honest_airplay_omits_screen_mirroring_bit_and_enforces_lan_trust_policy() {
    init_test_env();
    assert_eq!(
        AIRPLAY_HONEST_FEATURES_MASK & AIRPLAY_SCREEN_MIRRORING_BIT,
        0,
        "Screen Mirroring bit (0x80) must never be set in honest AirPlay features"
    );
    assert!(is_local_lan_peer(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(!is_local_lan_peer(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));

    let specs = build_bonjour_registration_specs(45678, "AA:BB:CC:DD:EE:FF", AirPlayTrustPolicy::LanPeers);
    let airplay_spec = specs
        .iter()
        .find(|s| s.iter().any(|a| a == "_airplay._tcp"))
        .expect("_airplay._tcp advertised when enabled");
    let features_arg = airplay_spec
        .iter()
        .find(|a| a.starts_with("features="))
        .expect("features TXT record");
    assert_eq!(features_arg, "features=0x22");

    let disabled_specs =
        build_bonjour_registration_specs(45678, "AA:BB:CC:DD:EE:FF", AirPlayTrustPolicy::Disabled);
    assert!(
        !disabled_specs.iter().any(|s| s.iter().any(|a| a == "_airplay._tcp")),
        "_airplay._tcp must not be advertised when AirPlay policy is Disabled"
    );

    let dir = temp_dir("honest-airplay");
    let (tx, _rx) = tokio::sync::broadcast::channel(32);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx));
    receiver.set_timing(Duration::from_secs(15), Duration::from_millis(0));

    let status = receiver.start(None).await.expect("start cast");
    let port = status.port.expect("port");
    let pin = status.pin.clone().expect("pin");

    // GET /server-info exposes honest features integer (34 = 0x22), never 0x5A7FFFF7.
    let (code, _, body) = http_request(port, "GET", "/server-info", &[], &[]).await;
    assert_eq!(code, 200);
    let plist = String::from_utf8(body).expect("plist utf8");
    assert!(plist.contains("<key>features</key><integer>34</integer>"));
    assert!(!plist.contains("1520435191"));

    // PairedOnly policy blocks unauthenticated PUT /photo with 401 and allows valid PIN.
    receiver
        .set_airplay_policy(AirPlayTrustPolicy::PairedOnly)
        .await;
    let img = make_slide_jpeg(88);
    let (unauth_code, _, _) = http_request(
        port,
        "PUT",
        "/photo",
        &[("Content-Type", "image/jpeg")],
        &img,
    )
    .await;
    assert_eq!(unauth_code, 401);

    let (auth_code, _, _) = http_request(
        port,
        "PUT",
        "/photo",
        &[("Content-Type", "image/jpeg"), ("X-Cast-Pin", &pin)],
        &img,
    )
    .await;
    assert_eq!(auth_code, 200);

    // Disabled policy rejects PUT /photo with 403 even with a valid PIN.
    receiver
        .set_airplay_policy(AirPlayTrustPolicy::Disabled)
        .await;
    let (disabled_code, _, _) = http_request(
        port,
        "PUT",
        "/photo",
        &[("Content-Type", "image/jpeg"), ("X-Cast-Pin", &pin)],
        &img,
    )
    .await;
    assert_eq!(disabled_code, 403);

    receiver.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn spatial_dhash_and_tile_sad_ignore_jpeg_recompression_and_catch_corner_stroke() {
    init_test_env();
    let dir = temp_dir("spatial-dhash");
    let base_png = make_study_page_png(256, 256, false);
    let stroke_png = make_study_page_png(256, 256, true);

    #[cfg(target_os = "macos")]
    let (img_q85, img_q60, img_stroke) = (
        encode_png_to_jpeg_quality(&base_png, 85, &dir, "page"),
        encode_png_to_jpeg_quality(&base_png, 60, &dir, "page"),
        encode_png_to_jpeg_quality(&stroke_png, 85, &dir, "page-stroke"),
    );
    #[cfg(not(target_os = "macos"))]
    let (img_q85, img_q60, img_stroke) = (base_png.clone(), base_png.clone(), stroke_png.clone());

    #[cfg(target_os = "macos")]
    assert_ne!(
        img_q85, img_q60,
        "JPEG q=85 and q=60 encodings must differ at the byte level"
    );

    let sig_q85 = compute_frame_signature(&img_q85);
    let sig_q60 = compute_frame_signature(&img_q60);
    let sig_stroke = compute_frame_signature(&img_stroke);

    let luma_q85 = sig_q85.luma.expect("q=85 16x16 luma grid");
    let luma_q60 = sig_q60.luma.expect("q=60 16x16 luma grid");
    let luma_stroke = sig_stroke.luma.expect("stroke 16x16 luma grid");

    let recompress_bits = hamming_distance(sig_q85.dhash, sig_q60.dhash);
    let recompress_tile = tile_max_delta(&luma_q85, &luma_q60);
    let (recompress_changed, _, _) = frames_visually_changed(&sig_q85, &sig_q60);
    assert!(
        recompress_bits < CHANGE_THRESHOLD_BITS,
        "JPEG q=85 vs q=60 dHash distance ({recompress_bits}) must stay below CHANGE_THRESHOLD_BITS ({CHANGE_THRESHOLD_BITS})"
    );
    assert!(
        recompress_tile < TILE_CHANGE_THRESHOLD,
        "JPEG q=85 vs q=60 tile delta ({recompress_tile}) must stay below TILE_CHANGE_THRESHOLD ({TILE_CHANGE_THRESHOLD})"
    );
    assert!(!recompress_changed, "JPEG recompression must not register as a visual change");

    let stroke_bits = hamming_distance(sig_q85.dhash, sig_stroke.dhash);
    let stroke_tile = tile_max_delta(&luma_q85, &luma_stroke);
    let (stroke_changed, _, _) = frames_visually_changed(&sig_q85, &sig_stroke);
    assert!(
        stroke_changed,
        "localized corner stroke must trigger capture (dhash_bits={stroke_bits}, tile_delta={stroke_tile})"
    );
    assert!(
        stroke_tile >= TILE_CHANGE_THRESHOLD || stroke_bits >= CHANGE_THRESHOLD_BITS,
        "localized corner stroke must exceed spatial or 4x4 tile threshold (bits={stroke_bits}, tile={stroke_tile})"
    );

    // End-to-end verification through CastReceiver::ingest_frame.
    let (tx, _rx) = tokio::sync::broadcast::channel(32);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx));
    receiver.set_timing(Duration::from_secs(60), Duration::from_millis(0));

    let ev1 = receiver
        .ingest_frame("Teacher iPad", Some("image/jpeg"), img_q85)
        .expect("ingest q85");
    assert!(ev1.captured_new_snapshot);
    assert_eq!(ev1.captured_count, 1);

    let ev2 = receiver
        .ingest_frame("Teacher iPad", Some("image/jpeg"), img_q60)
        .expect("ingest q60");
    assert!(
        !ev2.captured_new_snapshot,
        "re-encoded q=60 frame of same page must be deduplicated"
    );
    assert_eq!(ev2.captured_count, 1);

    let ev3 = receiver
        .ingest_frame("Teacher iPad", Some("image/jpeg"), img_stroke)
        .expect("ingest corner stroke");
    assert!(
        ev3.captured_new_snapshot,
        "localized corner handwriting stroke must trigger crisp snapshot capture"
    );
    assert_eq!(ev3.captured_count, 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn select_diverse_snapshots_and_prepare_cast_deck_context_capture_full_12_slide_session() {
    init_test_env();
    // 1. 16-frame mock cast session (12 distinct slides + 4 near-duplicates) yields 10..=12
    //    maximally distinct keyframes in chronological order (NOT capped at 2!).
    let mut mock_snaps = Vec::new();
    let distinct_hashes: [u64; 12] = [
        0x0000_0000_0000_0000,
        0xFFFF_FFFF_FFFF_FFFF,
        0xAAAA_AAAA_AAAA_AAAA,
        0x5555_5555_5555_5555,
        0xF0F0_F0F0_F0F0_F0F0,
        0x0F0F_0F0F_0F0F_0F0F,
        0xFF00_FF00_FF00_FF00,
        0x00FF_00FF_00FF_00FF,
        0xFFFF_0000_FFFF_0000,
        0x0000_FFFF_0000_FFFF,
        0xCCCC_3333_CCCC_3333,
        0x3333_CCCC_3333_CCCC,
    ];
    let topics = [
        "Kinematics displacement velocity vectors",
        "Newtons second law force mass acceleration",
        "Work energy theorem kinetic potential",
        "Conservation of linear momentum collisions",
        "Rotational inertia torque angular momentum",
        "Simple harmonic oscillation pendulum frequency",
        "Universal gravitation Kepler orbital periods",
        "Thermodynamics first law enthalpy entropy",
        "Electrostatics Coulomb field Gauss surface",
        "Circuits Ohm Kirchhoff resistance capacitance",
        "Magnetism Lorentz force Faraday induction",
        "Optics Snell refraction diffraction interference",
    ];
    let mut seq = 0u64;
    for i in 0..12 {
        seq += 1;
        mock_snaps.push(CastSnapshot {
            id: format!("slide-{seq}"),
            seq,
            captured_at: 1_700_000_000 + (seq as i64) * 60,
            device_name: "Lecture iPad".to_string(),
            mime_type: "image/jpeg".to_string(),
            size_bytes: 2048,
            change_score: 28,
            tile_max_delta: 0,
            path: format!("/tmp/mock-{seq}.jpg"),
            width: Some(1280),
            height: Some(720),
            dhash: distinct_hashes[i],
            ocr_text: Some(topics[i].to_string()),
        });
        // Inject 4 near-duplicate frames after slides 1, 4, 7, 10 (1-bit dHash jitter + same OCR).
        if matches!(i, 0 | 3 | 6 | 9) {
            seq += 1;
            mock_snaps.push(CastSnapshot {
                id: format!("dup-{seq}"),
                seq,
                captured_at: 1_700_000_000 + (seq as i64) * 60,
                device_name: "Lecture iPad".to_string(),
                mime_type: "image/jpeg".to_string(),
                size_bytes: 2048,
                change_score: 1,
                tile_max_delta: 0,
                path: format!("/tmp/mock-{seq}.jpg"),
                width: Some(1280),
                height: Some(720),
                dhash: distinct_hashes[i] ^ 0x1,
                ocr_text: Some(topics[i].to_string()),
            });
        }
    }
    assert_eq!(mock_snaps.len(), 16, "16-frame mock cast session");

    let diverse = select_diverse_snapshots(&mock_snaps, DEFAULT_DECK_MAX_SNAPSHOTS);
    assert!(
        (10..=12).contains(&diverse.len()),
        "expected 10..=12 distinct keyframes from 16-frame session, got {}",
        diverse.len()
    );
    assert_eq!(diverse.len(), 12, "all 12 distinct slides selected, all 4 near-duplicates dropped");
    assert!(
        diverse.iter().all(|s| !s.id.starts_with("dup-")),
        "near-duplicate frames must be excluded"
    );
    assert!(
        diverse.windows(2).all(|w| w[0].seq < w[1].seq),
        "selected keyframes must stay in chronological order"
    );

    // OCR-only diversity: identical visual template (same dHash) with distinct OCR text stays distinct.
    let template_snaps: Vec<CastSnapshot> = (0..12)
        .map(|i| CastSnapshot {
            id: format!("ocr-slide-{i}"),
            seq: (i + 1) as u64,
            captured_at: 1_700_000_000 + i as i64,
            device_name: "Lecture iPad".to_string(),
            mime_type: "image/jpeg".to_string(),
            size_bytes: 1024,
            change_score: 10,
            tile_max_delta: 0,
            path: format!("/tmp/ocr-{i}.jpg"),
            width: Some(1280),
            height: Some(720),
            dhash: 0x1234_5678_9ABC_DEF0,
            ocr_text: Some(topics[i].to_string()),
        })
        .collect();
    let ocr_diverse = select_diverse_snapshots(&template_snaps, DEFAULT_DECK_MAX_SNAPSHOTS);
    assert_eq!(ocr_diverse.len(), 12, "OCR diversity distinguishes same-template slides");

    // 2. End-to-end prepare_cast_deck_context on real AppState with 16 ingested frames + SensoryTimeline.
    let dir = temp_dir("deck-context");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: None,
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init AppState"),
    );
    state
        .cast
        .set_timing(Duration::from_secs(60), Duration::from_millis(0));
    for idx in 0u8..16u8 {
        let img = make_slide_jpeg(idx.wrapping_mul(13).wrapping_add(5));
        state
            .cast
            .ingest_frame("Lecture iPad", Some("image/jpeg"), img)
            .expect("ingest cast slide");
    }
    for (idx, snap) in state.cast.list_snapshots().iter().enumerate() {
        state.cast.update_snapshot_ocr(
            &snap.id,
            format!("Lecture topic {} formula section alpha{}", idx + 1, idx * 17),
        );
    }
    state
        .cast_sight
        .record_voice_observation("Professor emphasized conservation of energy on slide 3.");

    let (ctx, attachments) = prepare_cast_deck_context(&state, DEFAULT_DECK_MAX_SNAPSHOTS, None)
        .await
        .expect("prepare_cast_deck_context");
    assert!(
        (10..=12).contains(&ctx.selected_count),
        "expected 10..=12 selected keyframes, got {}",
        ctx.selected_count
    );
    assert_eq!(attachments.len(), ctx.selected_count);
    assert!(ctx.prompt.contains("conservation of energy"));

    // Verify the assembled prompt explicitly triggers BOTH `material` (formerly `slide-to-lesson`) and `slideshow`.
    let matched_ids: Vec<&str> = tutor::match_skills(&ctx.prompt)
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(
        matched_ids.contains(&"material"),
        "deck prompt must trigger material, got: {matched_ids:?}"
    );
    assert!(
        matched_ids.contains(&"slideshow"),
        "deck prompt must trigger slideshow, got: {matched_ids:?}"
    );

    // Command dispatch endpoint works too.
    let rpc = dispatch_command(&state, "cast_prepare_deck_context", json!({ "maxCount": 12 }))
        .await
        .expect("cast_prepare_deck_context RPC");
    assert_eq!(rpc["selectedCount"].as_u64(), Some(ctx.selected_count as u64));

    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

async fn read_sse_event(
    body: &mut hyper::body::Incoming,
    buf: &mut Vec<u8>,
) -> String {
    loop {
        if let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
            let chunk: Vec<u8> = buf.drain(..pos + 2).collect();
            return String::from_utf8_lossy(&chunk).into_owned();
        }
        let frame = timeout(Duration::from_secs(5), body.frame())
            .await
            .expect("sse frame timeout")
            .expect("unexpected EOF on SSE stream")
            .expect("sse body read error");
        if let Ok(data) = frame.into_data() {
            buf.extend_from_slice(&data);
        }
    }
}

#[tokio::test]
async fn remote_clicker_advances_deck_and_streams_teleprompter_notes_over_cast_events_sse() {
    init_test_env();
    let dir = temp_dir("wireless-clicker");
    let (tx, mut app_rx) = tokio::sync::broadcast::channel(64);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx));

    let status = receiver.start(None).await.expect("start cast");
    let port = status.port.expect("port");
    let pin = status.pin.clone().expect("pin");

    // Pair device to obtain a trust token (clicker works with trust token too!).
    let pair_body = json!({ "pin": pin, "deviceName": "Presenter Phone" }).to_string();
    let (pair_code, _, pair_resp) = http_request(
        port,
        "POST",
        "/api/cast/verify",
        &[("Content-Type", "application/json")],
        pair_body.as_bytes(),
    )
    .await;
    assert_eq!(pair_code, 200);
    let trust_token = serde_json::from_slice::<serde_json::Value>(&pair_resp)
        .expect("pair json")["trustToken"]
        .as_str()
        .expect("trustToken")
        .to_string();

    // Unauthenticated requests to /api/cast/events and /api/cast/remote are rejected with 401.
    let (unauth_ev, _, _) = http_request(port, "GET", "/api/cast/events", &[], &[]).await;
    assert_eq!(unauth_ev, 401);
    let (unauth_rem, _, _) = http_request(
        port,
        "POST",
        "/api/cast/remote",
        &[("Content-Type", "application/json")],
        br#"{"action":"next"}"#,
    )
    .await;
    assert_eq!(unauth_rem, 401);

    // Seed initial open `<didactum-deck>` state on slide 1.
    receiver.update_deck_state(Some(DeckState {
        slide_index: 0,
        slide_count: 4,
        build_step: 0,
        build_count: 1,
        title: "Why Orbits Work".to_string(),
        notes: "Start with Newton's cannonball analogy.".to_string(),
    }));

    // Connect to GET /api/cast/events?token=<trust_token> SSE stream.
    let tcp = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect sse");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .expect("sse http1 handshake");
    let conn_task = tokio::spawn(async move {
        let _ = conn.await;
    });
    let sse_req = http::Request::builder()
        .method("GET")
        .uri(format!("/api/cast/events?token={trust_token}"))
        .header("host", format!("127.0.0.1:{port}"))
        .body(Empty::<Bytes>::new())
        .expect("build sse req");
    let resp = timeout(Duration::from_secs(5), sender.send_request(sse_req))
        .await
        .expect("sse response timeout")
        .expect("sse response");
    assert_eq!(resp.status(), 200);
    assert!(resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .contains("text/event-stream"));
    let mut sse_body = resp.into_body();
    let mut sse_buf = Vec::new();

    // 1. Initial SSE event pushes slide 1 state & speaker notes immediately.
    let first_ev = read_sse_event(&mut sse_body, &mut sse_buf).await;
    assert!(first_ev.contains("event: deck"));
    assert!(first_ev.contains("Why Orbits Work"));
    assert!(first_ev.contains("Newton's cannonball analogy"));

    // Drain prior events before issuing remote click.
    while app_rx.try_recv().is_ok() {}

    // 2. Invalid action rejected with 400.
    let (bad_action, _, _) = http_request(
        port,
        "POST",
        "/api/cast/remote",
        &[
            ("Content-Type", "application/json"),
            ("X-Cast-Token", &trust_token),
        ],
        br#"{"action":"explode"}"#,
    )
    .await;
    assert_eq!(bad_action, 400);

    // 3. Valid remote clicker POST /api/cast/remote {"action":"next"} emits AppEvent::DeckCommand.
    let (rem_code, _, rem_body) = http_request(
        port,
        "POST",
        "/api/cast/remote",
        &[
            ("Content-Type", "application/json"),
            ("X-Cast-Token", &trust_token),
        ],
        br#"{"action":"next"}"#,
    )
    .await;
    assert_eq!(rem_code, 200);
    let rem_json: serde_json::Value = serde_json::from_slice(&rem_body).expect("rem json");
    assert_eq!(rem_json["ok"], true);
    assert_eq!(rem_json["action"], "next");

    let deck_cmd_ev = timeout(Duration::from_secs(2), app_rx.recv())
        .await
        .expect("deck command event timeout")
        .expect("deck command event");
    match deck_cmd_ev {
        AppEvent::DeckCommand(cmd) => {
            assert_eq!(cmd.action, "next");
            // Simulate ExplainerStage advancing `<didactum-deck>` and pushing slide 2 state back.
            receiver.update_deck_state(Some(DeckState {
                slide_index: 1,
                slide_count: 4,
                build_step: 0,
                build_count: 2,
                title: "Two Hohmann Burns".to_string(),
                notes: "Highlight prograde delta-v at periapsis and apoapsis.".to_string(),
            }));
        }
        other => panic!("expected AppEvent::DeckCommand, got {other:?}"),
    }

    // 4. SSE stream immediately delivers slide 2 updated teleprompter notes!
    let second_ev = read_sse_event(&mut sse_body, &mut sse_buf).await;
    assert!(second_ev.contains("event: deck"));
    assert!(second_ev.contains("Two Hohmann Burns"));
    assert!(second_ev.contains("prograde delta-v at periapsis and apoapsis"));

    drop(sse_body);
    drop(sender);
    conn_task.abort();
    receiver.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
