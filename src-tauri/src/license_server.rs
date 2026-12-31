//! Keeping a licence current with the publisher's server, for brands that name an `api_base`.
//!
//! The key on this Mac is enough by itself: without an answer nothing changes. A key that comes
//! back is checked exactly as one that is typed in, and kept only if it is worth as much.

use std::sync::Arc;
use std::time::Duration;

use protocol::clock::now_secs;
use protocol::ApiError;
use serde_json::{json, Value};

use crate::device_id::{self, device_id};
use crate::license::{self, Gate};
use crate::state::AppState;
use crate::telemetry::Consent;

const POST_TIMEOUT: Duration = Duration::from_secs(10);
const HOUR: Duration = Duration::from_secs(60 * 60);
const REFRESH_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// This close to the end of the term, a renewal is looked for more often.
const RENEWAL_DAYS: i64 = 7;
const RENEWAL_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// Where a build talks to, and what its keys are signed with.
#[derive(Clone, Copy)]
struct Publisher<'a> {
    api_base: &'a str,
    gate: Gate,
}

const BUILD: Publisher<'static> = Publisher { api_base: protocol::product::API_BASE, gate: Gate::BUILD };

impl Publisher<'_> {
    /// The stored key and what to send about it, or `None` where nothing may be asked.
    fn request(self, db: &db::DidactumDb, action: &str) -> Result<Option<(String, String, Value)>, ApiError> {
        let base = self.api_base.trim_end_matches('/');
        if !self.gate.enabled || base.is_empty() || Consent::read(db).offline_mode {
            return Ok(None);
        }
        let Some(key) = license::stored(db)? else {
            return Ok(None);
        };
        let body = json!({ "offline_key": key, "device_id": device_id(db, device_id::LICENSE)? });
        Ok(Some((key, format!("{base}/v1/license/{action}"), body)))
    }
}

/// Ask for the key as it stands now. `true` when there was an answer, or nothing to ask.
async fn refresh(publisher: Publisher<'static>, db: &db::DidactumDb) -> bool {
    let reading = db.clone();
    let request = tokio::task::spawn_blocking(move || publisher.request(&reading, "refresh")).await;
    let Ok(Ok(Some((sent, url, body)))) = request else {
        return true;
    };
    let answer = match local_engine::post_for_json(&url, body, POST_TIMEOUT).await {
        Ok((200, answer)) => answer,
        Ok((status, _)) => {
            tracing::info!(status, "licence not refreshed");
            return false;
        }
        Err(error) => {
            tracing::info!(%error, "licence not refreshed");
            return false;
        }
    };
    if let Some(fresh) = answer["offline_key"].as_str().map(str::to_string) {
        let db = db.clone();
        let kept = tokio::task::spawn_blocking(move || license::renew(&db, publisher.gate, &sent, &fresh)).await;
        match kept {
            Ok(Ok(true)) => tracing::info!("licence refreshed"),
            Ok(Ok(false)) => {}
            Ok(Err(error)) => tracing::warn!(error = %error.message, "a refreshed licence was not kept"),
            Err(error) => tracing::warn!(%error, "a refreshed licence was not kept"),
        }
    }
    true
}

/// Refresh at launch and every day after, and more often as the term runs out.
pub async fn refresh_in_background(state: Arc<AppState>) {
    if !Gate::BUILD.enabled || BUILD.api_base.is_empty() {
        return;
    }
    let db = state.machine_db.clone();
    drop(state);
    loop {
        let answered = refresh(BUILD, &db).await;
        let reading = db.clone();
        let days_left = tokio::task::spawn_blocking(move || license::days_left(&reading, Gate::BUILD, now_secs()))
            .await
            .ok()
            .flatten();
        tokio::time::sleep(match days_left {
            _ if !answered => HOUR,
            Some(days) if days <= RENEWAL_DAYS => RENEWAL_EVERY,
            _ => REFRESH_EVERY,
        })
        .await;
    }
}

/// Give this Mac's place on the licence back, if the server can be reached, and forget the key.
pub async fn deactivate(state: &Arc<AppState>) -> Result<(), ApiError> {
    deactivate_with(BUILD, &state.machine_db).await
}

async fn deactivate_with(publisher: Publisher<'static>, db: &db::DidactumDb) -> Result<(), ApiError> {
    let failed = |e: tokio::task::JoinError| ApiError::internal(format!("background task failed: {e}"));
    let reading = db.clone();
    let request = tokio::task::spawn_blocking(move || publisher.request(&reading, "deactivate")).await.map_err(failed)?;
    if let Ok(Some((_, url, body))) = request {
        match local_engine::post_json(&url, body, POST_TIMEOUT).await {
            Ok(outcome) if (200..300).contains(&outcome.status) => {}
            Ok(outcome) => tracing::warn!(status = outcome.status, "the server kept this Mac on the licence"),
            Err(error) => tracing::warn!(%error, "the server was not told this Mac left the licence"),
        }
    }
    let db = db.clone();
    tokio::task::spawn_blocking(move || license::remove(&db)).await.map_err(failed)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::tests::{key, publisher};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Answers each request with the next of `answers`, and hands back what was asked.
    async fn server(answers: Vec<(u16, Value)>) -> (&'static str, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut asked = Vec::new();
            for (status, answer) in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"}") {
                    stream.read_buf(&mut request).await.unwrap();
                }
                asked.push(String::from_utf8(request).unwrap());
                let body = answer.to_string();
                let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
            asked
        });
        (Box::leak(url.into_boxed_str()), task)
    }

    #[tokio::test]
    async fn a_refresh_keeps_only_a_signed_key_worth_as_much_and_deactivating_always_forgets() {
        let (pair, gate) = publisher();
        let year = |end: &str| key(&pair, &format!(r#"{{"plan":"pro","updates_until":"{end}","perpetual_fallback_version":"1.8"}}"#));
        let (held, renewed) = (year("2027-06-30"), year("2028-06-30"));
        let mut forged = renewed.clone();
        forged.replace_range(6..8, "xx");
        let answers = vec![
            (503, json!({})),
            (200, json!({ "offline_key": null })),
            (200, json!({ "offline_key": forged })),
            (200, json!({ "offline_key": year("2026-06-30") })),
            (200, json!({ "offline_key": key(&pair, r#"{"plan":"pro","updates_until":"2029-06-30"}"#) })),
            (200, json!({ "offline_key": renewed })),
            (500, json!({})),
        ];
        let unkept = answers.len() - 2;
        let (api_base, asked) = server(answers).await;
        let build = Publisher { api_base, gate };
        let db = db::DidactumDb::open_in_memory().unwrap();
        db.set_setting("offline_mode", &json!(false)).unwrap();
        license::activate(&db, gate, &held).unwrap();

        for turn in 0..unkept {
            assert_eq!(refresh(build, &db).await, turn > 0);
            assert_eq!(license::stored(&db).unwrap().as_ref(), Some(&held), "answer {turn}");
        }
        refresh(build, &db).await;
        assert_eq!(license::stored(&db).unwrap(), Some(renewed));

        // Strict Offline Mode asks nobody. The server's refusal does not keep the key here.
        db.set_setting("offline_mode", &json!(true)).unwrap();
        assert!(build.request(&db, "refresh").unwrap().is_none());
        db.set_setting("offline_mode", &json!(false)).unwrap();
        deactivate_with(build, &db).await.unwrap();
        assert_eq!(license::stored(&db).unwrap(), None);

        let asked = asked.await.unwrap();
        assert!(asked[0].starts_with("POST /v1/license/refresh "));
        assert!(asked.last().unwrap().starts_with("POST /v1/license/deactivate "));
        let id = device_id(&db, device_id::LICENSE).unwrap();
        assert!(asked.iter().all(|r| r.contains(&id)), "the same Mac each time");
        assert_ne!(id, device_id(&db, device_id::BENCHMARK).unwrap());
    }
}
