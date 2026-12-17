//! Live study follow-along: who may open `/study`, what the page gives away, and what followers hear.

use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use didactum_desktop_lib::cast::{ENV_CAST_BIND, ENV_CAST_NO_DISCOVERY};
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use didactum_desktop_lib::tutor_host::AppTutorHost;
use protocol::{Difficulty, ExplainerKind};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tutor::{CreateExplainerRequest, TutorHost};

const LESSON: &str = r#"<!doctype html><html><head><title>Tides</title></head><body>
<didactum-deck><didactum-slide><h1>Tides</h1><aside data-notes><div>NOTE-SECRET</div></aside></didactum-slide>
<didactum-slide><didactum-quiz><script type="application/json">[{"q":"What raises tides?","options":["Moon","Wind"],"answer":0,"explanation":"EXPLAIN-SECRET"}]</script></didactum-quiz>
<didactum-solve data-answer="SOLVE-SECRET &#8212; caf&#xE9;&hellip;">How many a day?</didactum-solve></didactum-slide></didactum-deck>
</body></html>"#;

async fn open(port: u16, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.expect("write");
    stream
}

async fn get(port: u16, path: &str) -> (u16, String) {
    let mut stream = open(port, path).await;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text.split_whitespace().nth(1).and_then(|s| s.parse().ok()).expect("status");
    (status, text)
}

/// Everything the stream says until it is quiet.
async fn heard(stream: &mut TcpStream) -> String {
    let mut all = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(Ok(n)) = timeout(Duration::from_millis(400), stream.read(&mut chunk)).await {
        if n == 0 {
            break;
        }
        all.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8_lossy(&all).into_owned()
}

async fn lesson(host: &AppTutorHost, slug: &str, html: &str) -> String {
    host.create_explainer(CreateExplainerRequest {
        title: slug.into(),
        slug: slug.into(),
        kind: ExplainerKind::Explainer,
        difficulty: Difficulty::Introductory,
        summary: "s".into(),
        subject_name: None,
        topic_name: None,
        tags: Vec::new(),
        html: html.into(),
        version_note: "first".into(),
    })
    .await
    .expect("create")
    .explainer_id
}

fn deck(id: &str, slide: usize) -> Value {
    json!({ "explainerId": id, "deckState": {
        "slideIndex": slide, "slideCount": 3, "buildStep": 0, "buildCount": 0,
        "title": "TITLE-SECRET", "notes": "NOTE-SECRET"
    }})
}

#[tokio::test]
async fn followers_get_a_sealed_lesson_and_only_the_slide_position() {
    std::env::set_var(ENV_CAST_BIND, "127.0.0.1:0");
    std::env::set_var(ENV_CAST_NO_DISCOVERY, "1");
    let dir = std::env::temp_dir().join(format!("didactum-cast-study-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_omlx_url: Some("http://127.0.0.1:9".to_string()),
            external_omlx_api_key: None,
            omlx_binary_override: None,
        })
        .await
        .expect("init state"),
    );
    let host = AppTutorHost::new(Arc::clone(&state));
    let id = lesson(&host, "tides", LESSON).await;
    let other = lesson(&host, "optics", "<!doctype html><html><body>other</body></html>").await;

    // The presenter's own saved work on the lesson.
    let saved = json!({ "explainerId": id, "changes": [["notebook", "\"PROGRESS-SECRET\""]] });
    dispatch_command(&state, "explainer_store_patch", saved).await.expect("store");

    let status = dispatch_command(&state, "cast_share_lesson", json!({ "explainerId": id }))
        .await
        .expect("share");
    let port = u16::try_from(status["port"].as_u64().expect("port")).expect("u16");
    let pin = status["pin"].as_str().expect("pin").to_string();
    let url = status["study"]["url"].as_str().expect("study url");
    let key = url.split_once("key=").expect("key in link").1.to_string();
    assert!(status["study"]["qrSvg"].as_str().is_some_and(|s| s.starts_with("<svg ")));

    // Only the link's key, the PIN or a trust token opens the page.
    assert_eq!(get(port, "/study").await.0, 401);
    assert_eq!(get(port, "/study?key=0000000000000000").await.0, 401);
    assert_eq!(get(port, &format!("/study?pin={pin}")).await.0, 200);
    let (code, page) = get(port, &format!("/study?key={key}")).await;
    assert_eq!(code, 200);
    assert!(page.contains("content-security-policy: sandbox allow-scripts"));
    assert!(page.contains(&format!("connect-src http://127.0.0.1:{port} ")));
    for secret in ["PROGRESS-SECRET", "NOTE-SECRET", "EXPLAIN-SECRET", "SOLVE-SECRET", r#""answer":0"#] {
        assert!(!page.contains(secret), "{secret} reached the follower");
    }
    // The answers are still there for the kit to mark with.
    let sealed = page.split("data-sealed>").nth(1).and_then(|s| s.split('<').next()).expect("sealed quiz");
    let quiz: Value = serde_json::from_slice(&STANDARD.decode(sealed).expect("base64")).expect("json");
    assert_eq!(quiz[0]["answer"], 0);
    assert_eq!(quiz[0]["explanation"], "EXPLAIN-SECRET");
    assert!(page.contains(&format!("data-sealed=\"{}\"", STANDARD.encode("SOLVE-SECRET — café…"))));

    let (code, copy) = get(port, &format!("/study?key={key}&download=1")).await;
    assert_eq!(code, 200);
    assert!(copy.contains("content-disposition: attachment; filename=\"tides.html\""));
    assert!(copy.contains("connect-src 'none'") && !copy.contains("EventSource"));

    // The key is not a casting credential.
    assert_eq!(get(port, &format!("/api/cast/events?token={key}")).await.0, 401);

    let mut follower = open(port, &format!("/api/cast/events?key={key}")).await;
    assert!(heard(&mut follower).await.contains("event: lesson"));
    dispatch_command(&state, "cast_update_deck_state", deck(&id, 1)).await.expect("deck");
    let moved = heard(&mut follower).await;
    assert!(moved.contains(r#""slideIndex":1"#), "{moved}");
    assert!(!moved.contains("SECRET"), "{moved}");
    // Another lesson's deck moves nobody, and Teacher Sight stays with the sender.
    dispatch_command(&state, "cast_update_deck_state", deck(&other, 2)).await.expect("deck");
    dispatch_command(&state, "cast_share_lesson", json!({ "explainerId": other, "refresh": true }))
        .await
        .expect("refresh of an unshared lesson");
    let quiet = heard(&mut follower).await;
    assert!(!quiet.contains("event:"), "{quiet}");

    // Stopping the share closes the link and leaves the cast running; sharing again reopens it.
    let stopped = dispatch_command(&state, "cast_unshare_lesson", json!({ "explainerId": id }))
        .await
        .expect("unshare");
    assert!(stopped["study"].is_null() && stopped["running"] == true, "{stopped}");
    assert_eq!(get(port, &format!("/study?key={key}")).await.0, 401);
    let again = dispatch_command(&state, "cast_share_lesson", json!({ "explainerId": id }))
        .await
        .expect("share again");
    let again = again["study"]["url"].as_str().expect("study url");
    let key = again.split_once("key=").expect("key in link").1.to_string();

    // Deleting the lesson withdraws it.
    dispatch_command(&state, "delete_explainer", json!({ "explainerId": id })).await.expect("delete");
    assert_eq!(get(port, &format!("/study?key={key}")).await.0, 401);
    assert_eq!(get(port, &format!("/study?pin={pin}")).await.0, 404);

    dispatch_command(&state, "cast_stop", json!({})).await.expect("stop");
    let _ = std::fs::remove_dir_all(&dir);
}
