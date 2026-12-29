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
use tutor::{CreateExplainerRequest, PatchExplainerRequest, TutorHost};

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

async fn post_json(port: u16, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let mut extra = String::new();
    for (k, v) in headers {
        extra.push_str(&format!("{k}: {v}\r\n"));
    }
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text.split_whitespace().nth(1).and_then(|s| s.parse().ok()).expect("status");
    let body_text = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    (status, body_text)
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
            external_server_url: Some("http://127.0.0.1:9".to_string()),
            external_server_api_key: None,
            local_engine_binary_override: None,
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

    assert!(page.contains("data-didactum-pulse"));
    assert!(page.contains(r#"data-pulse="got_it""#));
    assert!(page.contains(r#"data-pulse="lost""#));
    assert!(page.contains("/api/cast/study/pulse?"));

    let (code, copy) = get(port, &format!("/study?key={key}&download=1")).await;
    assert_eq!(code, 200);
    assert!(copy.contains("content-disposition: attachment; filename=\"tides.html\""));
    assert!(
        copy.contains("connect-src 'none'")
            && !copy.contains("EventSource")
            && !copy.contains("data-didactum-pulse")
            && !copy.contains("/api/cast/study/pulse")
    );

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

#[tokio::test]
async fn pulse_requires_auth_aggregates_per_slide_tracks_followers_and_refreshes_on_repair() {
    std::env::set_var(ENV_CAST_BIND, "127.0.0.1:0");
    std::env::set_var(ENV_CAST_NO_DISCOVERY, "1");
    let dir = std::env::temp_dir().join(format!("didactum-cast-pulse-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: Some("http://127.0.0.1:9".to_string()),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init state"),
    );
    let host = AppTutorHost::new(Arc::clone(&state));
    let id = lesson(&host, "tides", LESSON).await;

    let status = dispatch_command(&state, "cast_share_lesson", json!({ "explainerId": id }))
        .await
        .expect("share");
    let port = u16::try_from(status["port"].as_u64().expect("port")).expect("u16");
    let pin = status["pin"].as_str().expect("pin").to_string();
    let url = status["study"]["url"].as_str().expect("study url");
    let key = url.split_once("key=").expect("key in link").1.to_string();

    // Pair a trust token via /api/cast/verify so key, PIN, and token auth are all tested.
    let (vcode, vbody) = post_json(port, "/api/cast/verify", &[], &json!({ "pin": pin }).to_string()).await;
    assert_eq!(vcode, 200, "{vbody}");
    let vjson: Value = serde_json::from_str(&vbody).expect("verify json");
    let trust_token = vjson["trustToken"].as_str().expect("trustToken").to_string();

    // Unauthenticated or wrong-key pulse requests fail closed.
    assert_eq!(
        post_json(port, "/api/cast/study/pulse", &[], r#"{"slideIndex":0,"signal":"got_it"}"#).await.0,
        401
    );
    assert_eq!(
        post_json(
            port,
            "/api/cast/study/pulse?key=0000000000000000",
            &[],
            r#"{"slideIndex":0,"signal":"got_it"}"#,
        )
        .await
        .0,
        401
    );
    // Invalid signal or empty pulse payload returns 400.
    assert_eq!(
        post_json(
            port,
            &format!("/api/cast/study/pulse?key={key}"),
            &[],
            r#"{"slideIndex":0,"signal":"bogus"}"#,
        )
        .await
        .0,
        400
    );
    assert_eq!(
        post_json(
            port,
            &format!("/api/cast/study/pulse?key={key}"),
            &[],
            r#"{"slideIndex":0,"missedConcepts":[]}"#,
        )
        .await
        .0,
        400
    );

    // Connect two SSE followers (/study key + PIN study=1) and verify live follower count.
    let mut events_rx = state.event_tx.subscribe();
    let mut f1 = open(port, &format!("/api/cast/events?key={key}")).await;
    let init_f1 = heard(&mut f1).await;
    assert!(init_f1.contains("event: lesson"), "{init_f1}");

    let mut f2 = open(port, &format!("/api/cast/events?study=1&pin={pin}")).await;
    let init_f2 = heard(&mut f2).await;
    assert!(init_f2.contains("event: lesson"), "{init_f2}");

    let after_join = dispatch_command(&state, "cast_status", json!({})).await.expect("status");
    assert_eq!(after_join["study"]["followers"], 2, "{after_join}");

    // Submit pulses via key, PIN, and trust token; response stays minimal (no PII or answers).
    let (c1, b1) = post_json(
        port,
        &format!("/api/cast/study/pulse?key={key}"),
        &[],
        r#"{"slideIndex":0,"signal":"got_it"}"#,
    )
    .await;
    assert_eq!(c1, 200);
    assert_eq!(b1, r#"{"ok":true}"#);

    let (c2, b2) = post_json(
        port,
        &format!("/api/cast/study/pulse?pin={pin}"),
        &[],
        r#"{"slideIndex":1,"signal":"lost","missedConcepts":["Lunar torque","Spring tides"]}"#,
    )
    .await;
    assert_eq!(c2, 200);
    assert_eq!(b2, r#"{"ok":true}"#);

    let (c3, b3) = post_json(
        port,
        "/api/cast/study/pulse",
        &[("X-Cast-Token", &trust_token)],
        r#"{"slideIndex":1,"signal":"explain_again","missedConcepts":["Lunar torque"]}"#,
    )
    .await;
    assert_eq!(c3, 200);
    assert_eq!(b3, r#"{"ok":true}"#);

    let with_pulse = dispatch_command(&state, "cast_status", json!({})).await.expect("status");
    assert_eq!(with_pulse["study"]["pulse"]["gotIt"], 1, "{with_pulse}");
    assert_eq!(with_pulse["study"]["pulse"]["lost"], 2, "{with_pulse}");
    assert_eq!(
        with_pulse["study"]["pulse"]["slides"],
        json!([
            { "slideIndex": 0, "gotIt": 1, "lost": 0 },
            { "slideIndex": 1, "gotIt": 0, "lost": 2 }
        ])
    );
    assert_eq!(
        with_pulse["study"]["pulse"]["missedConcepts"],
        json!([
            { "concept": "Lunar torque", "count": 2 },
            { "concept": "Spring tides", "count": 1 }
        ])
    );
    // Ensure a live CastStatus event carried the updated pulse.
    let mut saw_cast_status_pulse = false;
    while let Ok(ev) = events_rx.try_recv() {
        if let didactum_desktop_lib::state::AppEvent::CastStatus(cs) = ev {
            if cs.study.as_ref().is_some_and(|s| s.pulse.lost == 2 && s.followers == 2) {
                saw_cast_status_pulse = true;
            }
        }
    }
    assert!(saw_cast_status_pulse, "expected AppEvent::CastStatus with live follower + pulse counts");

    // Disconnect one follower and verify follower count drops back to 1.
    drop(f2);
    let mut followers_after_drop = 2;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let st = dispatch_command(&state, "cast_status", json!({})).await.expect("status");
        followers_after_drop = st["study"]["followers"].as_u64().unwrap_or(99);
        if followers_after_drop == 1 {
            break;
        }
    }
    assert_eq!(followers_after_drop, 1, "expected follower count to drop to 1 after SSE close");

    // Tutor patches the lesson and Stage refreshes /study -> follower gets bumped revision over SSE and stale pulse resets.
    let repaired_html = LESSON.replace("How many a day?", "How many high tides occur each day?");
    let patched = host
        .patch_explainer(PatchExplainerRequest {
            explainer_id: id.clone(),
            title: None,
            summary: None,
            difficulty: None,
            tags: None,
            html: repaired_html,
            version_note: "clarified tides".into(),
        })
        .await
        .expect("patch");
    let refreshed = dispatch_command(
        &state,
        "cast_share_lesson",
        json!({ "explainerId": id, "version": patched.version, "refresh": true }),
    )
    .await
    .expect("refresh share");
    assert_eq!(refreshed["study"]["followers"], 1, "{refreshed}");
    assert_eq!(refreshed["study"]["pulse"]["gotIt"], 0, "{refreshed}");
    assert_eq!(refreshed["study"]["pulse"]["lost"], 0, "{refreshed}");

    let sse_refresh = heard(&mut f1).await;
    assert!(sse_refresh.contains("event: lesson"), "{sse_refresh}");
    assert!(sse_refresh.contains(r#""revision":2"#), "{sse_refresh}");

    // Unsharing rejects subsequent pulse submissions (401 by key, 404 by PIN).
    dispatch_command(&state, "cast_unshare_lesson", json!({ "explainerId": id }))
        .await
        .expect("unshare");
    assert_eq!(
        post_json(
            port,
            &format!("/api/cast/study/pulse?key={key}"),
            &[],
            r#"{"slideIndex":0,"signal":"got_it"}"#,
        )
        .await
        .0,
        401
    );
    assert_eq!(
        post_json(
            port,
            &format!("/api/cast/study/pulse?pin={pin}"),
            &[],
            r#"{"slideIndex":0,"signal":"got_it"}"#,
        )
        .await
        .0,
        404
    );

    drop(f1);
    dispatch_command(&state, "cast_stop", json!({})).await.expect("stop");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn seal_lesson_hides_solve_step_answers_and_trap_keys() {
    let html = r#"<!doctype html><html><head><script data-didactum-offline>{}</script></head><body>
<didactum-solve data-concept="algebra" data-traps='{"TRAP-KEY-ROOT":"TRAP-HINT-ROOT"}' data-steps='[{"prompt":"P","answer":"STEP-JSON-ANS"}]'>
  <section data-answer="STEP-1-SECRET" data-traps='{"TRAP-KEY-STEP":"TRAP-HINT-STEP"}'>Step 1</section>
  <section data-answer="STEP-2-SECRET">Step 2</section>
  <script type="application/json">[{"prompt":"J","answer":"SCRIPT-SECRET","traps":{"SCRIPT-TRAP":"SCRIPT-HINT"}}]</script>
</didactum-solve>
</body></html>"#;

    let sealed = didactum_desktop_lib::cast_study::seal_lesson(html);
    for secret in [
        "STEP-1-SECRET",
        "STEP-2-SECRET",
        "TRAP-KEY-ROOT",
        "TRAP-HINT-ROOT",
        "TRAP-KEY-STEP",
        "TRAP-HINT-STEP",
        "STEP-JSON-ANS",
        "SCRIPT-SECRET",
        "SCRIPT-TRAP",
        "SCRIPT-HINT",
    ] {
        assert!(!sealed.contains(secret), "{secret} leaked in sealed HTML: {sealed}");
    }
    assert!(sealed.contains("data-sealed-traps="));
    assert!(sealed.contains("data-sealed-steps="));
    assert!(sealed.contains(&format!("data-sealed=\"{}\"", STANDARD.encode("STEP-1-SECRET"))));
    assert!(sealed.contains(&format!("data-sealed=\"{}\"", STANDARD.encode("STEP-2-SECRET"))));

    let unsealed_doc = didactum_desktop_lib::cast_study::with_unseal(&sealed);
    assert!(unsealed_doc.contains("data-didactum-unseal"));
    assert!(unsealed_doc.contains("data-sealed-traps"));
    assert!(unsealed_doc.contains("data-sealed-steps"));
}
