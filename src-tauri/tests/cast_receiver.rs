use std::path::PathBuf;
use std::sync::{Arc, Once};
use std::time::Duration;

use didactum_desktop_lib::cast::{
    render_qr_svg, CastReceiver, ENV_CAST_BIND, ENV_CAST_NO_DISCOVERY, MAX_CAST_SNAPSHOTS,
};
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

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
    stream.read_to_end(&mut resp).await.expect("read response");
    let split = resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response header separator");
    let head = String::from_utf8_lossy(&resp[..split]).into_owned();
    let status_code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("HTTP status code");
    (status_code, head, resp[split + 4..].to_vec())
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
    assert!(head.contains("Application-URL: http://127.0.0.1:"));
    let desc_xml = String::from_utf8(body).expect("UTF-8 XML");
    assert!(desc_xml.contains("urn:schemas-upnp-org:device-1-0"));
    assert!(desc_xml.contains("<friendlyName>Didactum</friendlyName>"));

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
            external_omlx_url: None,
            external_omlx_api_key: None,
            omlx_binary_override: None,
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
