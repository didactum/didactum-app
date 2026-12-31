//! A licence and the publisher's server, for brands that name an `api_base`.
//!
//! The key on this Mac is enough by itself: without an answer nothing changes. A key that comes
//! back is checked exactly as one that is typed in, and kept only if it is worth as much. Only the
//! short key an account shows needs the server, which gives the signed one for it.

use std::sync::Arc;
use std::time::Duration;

use protocol::clock::now_secs;
use protocol::{ApiError, ErrorCode};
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
    /// Where to ask, or `None` where nothing may be asked.
    fn url(self, db: &db::DidactumDb, action: &str) -> Option<String> {
        let base = self.api_base.trim_end_matches('/');
        let may_ask = self.gate.enabled && !base.is_empty() && !Consent::read(db).offline_mode;
        may_ask.then(|| format!("{base}/v1/license/{action}"))
    }

    /// The stored key and what to send about it, or `None` where nothing may be asked.
    fn request(self, db: &db::DidactumDb, action: &str) -> Result<Option<(String, String, Value)>, ApiError> {
        let Some((url, key)) = self.url(db, action).zip(license::stored(db)?) else {
            return Ok(None);
        };
        let body = json!({ "offline_key": key, "device_id": device_id(db, device_id::LICENSE)? });
        Ok(Some((key, url, body)))
    }
}

/// What the server says went wrong, when it says so in words for a person.
fn refusal(answer: &Value) -> Option<String> {
    let said = answer["error"]["message"].as_str()?.trim();
    let plain = !said.is_empty() && said.chars().count() <= 400 && !said.chars().any(char::is_control);
    plain.then(|| said.to_string())
}

fn failed(error: tokio::task::JoinError) -> ApiError {
    ApiError::internal(format!("background task failed: {error}"))
}

/// Take the key a person typed: a signed one, or the short one their account shows.
pub async fn activate(state: &Arc<AppState>, typed: &str) -> Result<(), ApiError> {
    activate_with(BUILD, &state.machine_db, typed).await
}

async fn activate_with(publisher: Publisher<'static>, db: &db::DidactumDb, typed: &str) -> Result<(), ApiError> {
    let gate = publisher.gate;
    let typed: String = typed.chars().filter(|c| !c.is_whitespace()).collect();
    let signed = gate.enabled && license::verify(&typed, gate).is_ok();
    let keep = |key: String, pending: bool| {
        let db = db.clone();
        async move {
            let kept = move || {
                license::activate(&db, gate, &key)?;
                license::set_pending_enroll(&db, pending)
            };
            tokio::task::spawn_blocking(kept).await.map_err(failed)?
        }
    };
    // A signed key has dots and a short one has none: a damaged one is never sent anywhere.
    let short = !typed.contains('.') && (8..=64).contains(&typed.len());
    if publisher.api_base.is_empty() || !(signed || short) {
        return keep(typed, true).await;
    }
    let reading = db.clone();
    let asking = move || Ok::<_, ApiError>((publisher.url(&reading, "activate"), device_id(&reading, device_id::LICENSE)?));
    let (url, device) = tokio::task::spawn_blocking(asking).await.map_err(failed)??;
    let Some(url) = url else {
        return match signed {
            true => keep(typed, true).await,
            false if !gate.enabled => keep(typed, true).await,
            false => Err(ApiError::unavailable("This key is checked online once. Turn off Offline Mode, then activate it.")),
        };
    };
    let kind = if signed { "offline_key" } else { "license_key" };
    let body = json!({ kind: typed, "device_id": device });
    let (status, answer) = match local_engine::post_for_json(&url, body, POST_TIMEOUT).await {
        Ok(answer) => answer,
        Err(error) => {
            tracing::info!(%error, "the licence server was not reached");
            (0, Value::Null)
        }
    };
    let fresh = answer["offline_key"].as_str().filter(|key| status == 200 && license::verify(key, gate).is_ok());
    match (status, fresh) {
        (_, Some(fresh)) => keep(fresh.to_string(), false).await,
        (409, _) => {
            let why = refusal(&answer).unwrap_or_else(|| "This licence is already in use on as many Macs as it covers.".into());
            Err(ApiError::conflict(why))
        }
        // The signature is proof enough. This Mac takes its place once the server answers.
        _ if signed => keep(typed, true).await,
        (400..=499, _) => {
            let why = refusal(&answer).unwrap_or_else(|| "That licence key was not accepted.".into());
            Err(ApiError::bad_request(why))
        }
        _ => Err(ApiError::unavailable("The licence server did not answer. Check your connection and try again.")),
    }
}

fn is_email(text: &str) -> bool {
    let Some((name, domain)) = text.split_once('@') else {
        return false;
    };
    let plain = |part: &str| !part.is_empty() && !part.contains(|c: char| c == '@' || c.is_whitespace() || c.is_control());
    let ending = domain.rsplit_once('.').map(|(host, ending)| !host.is_empty() && ending.chars().count() >= 2);
    text.len() <= 254 && name.len() <= 64 && plain(name) && plain(domain) && ending == Some(true)
}

/// Have the server email the keys bought with `email` to that address. The answer is the same
/// whether there are any or not.
pub async fn recover(state: &Arc<AppState>, email: &str) -> Result<Value, ApiError> {
    recover_with(BUILD, &state.machine_db, email).await
}

async fn recover_with(publisher: Publisher<'static>, db: &db::DidactumDb, email: &str) -> Result<Value, ApiError> {
    if !publisher.gate.enabled || publisher.api_base.is_empty() {
        return Err(ApiError::bad_request("This app has no licence server to ask."));
    }
    let email = email.trim();
    if !is_email(email) {
        return Err(ApiError::bad_request("That isn’t a full email address."));
    }
    let reading = db.clone();
    let url = tokio::task::spawn_blocking(move || publisher.url(&reading, "recover")).await.map_err(failed)?;
    let url = url.ok_or_else(|| ApiError::unavailable("Turn off Offline Mode to have your key sent."))?;
    match local_engine::post_for_json(&url, json!({ "email": email }), POST_TIMEOUT).await {
        Ok((200, _)) => Ok(json!({ "message": "If a licence matches that address, its key is on the way." })),
        Ok((429, _)) => Err(ApiError::new(ErrorCode::Unavailable, "Too many tries. Wait a minute, then try again.")),
        other => {
            tracing::info!(status = other.ok().map(|(status, _)| status), "a licence key was not sent");
            Err(ApiError::unavailable("The licence server did not answer. Check your connection and try again."))
        }
    }
}

/// Ask for the key as it stands now, taking this Mac's place on the licence first if the server
/// has not heard of it. `true` when there was an answer, or nothing to ask.
async fn refresh(publisher: Publisher<'static>, db: &db::DidactumDb) -> bool {
    let reading = db.clone();
    let request = tokio::task::spawn_blocking(move || {
        let pending = license::pending_enroll(&reading)?;
        let action = if pending { "activate" } else { "refresh" };
        Ok::<_, ApiError>(publisher.request(&reading, action)?.map(|request| (pending, request)))
    });
    let Ok(Ok(Some((pending, (sent, url, body))))) = request.await else {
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
    if pending {
        let (db, sent) = (db.clone(), sent.clone());
        let enrolled = tokio::task::spawn_blocking(move || match license::stored(&db)? {
            Some(held) if held == sent => license::set_pending_enroll(&db, false),
            // Another key was typed in meanwhile, with a place of its own to take.
            _ => Ok(()),
        });
        if !matches!(enrolled.await, Ok(Ok(()))) {
            return false;
        }
    }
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
        let due = tokio::task::spawn_blocking(move || {
            let waiting = license::stored(&reading).ok().flatten().is_some() && license::pending_enroll(&reading).unwrap_or(false);
            (waiting, license::days_left(&reading, Gate::BUILD, now_secs()))
        });
        let (waiting, days_left) = due.await.unwrap_or_default();
        tokio::time::sleep(match days_left {
            _ if !answered || waiting => HOUR,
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
        license::set_pending_enroll(&db, false).unwrap();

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
    #[tokio::test]
    async fn a_signed_key_works_unheard_and_a_short_one_is_exchanged() {
        let (pair, gate) = publisher();
        let signed = |end: &str| key(&pair, &format!(r#"{{"plan":"pro","updates_until":"{end}"}}"#));
        let (typed, fresh) = (signed("2027-06-30"), signed("2028-06-30"));
        let full = json!({ "error": { "code": "device_limit", "message": "In use on 2 Macs." } });
        let (api_base, asked) = server(vec![
            (409, full.clone()),
            (503, json!({})),
            (409, full),
            (200, json!({ "offline_key": fresh })),
            (200, json!({ "offline_key": fresh })),
            (404, json!({ "error": { "code": "unknown_license", "message": "Not one of ours." } })),
            (200, json!({ "offline_key": "ACME1.e30.e30" })),
            (200, json!({ "offline_key": fresh })),
        ])
        .await;
        let build = Publisher { api_base, gate };
        let db = db::DidactumDb::open_in_memory().unwrap();
        let now = || (license::stored(&db).unwrap(), license::pending_enroll(&db).unwrap());
        let short = "AC-7Q2M-K4XR-91TD";

        // Offline: the signature is enough, a short key says what it needs, and nobody is asked.
        db.set_setting("offline_mode", &json!(true)).unwrap();
        activate_with(build, &db, &typed).await.unwrap();
        assert_eq!(now(), (Some(typed.clone()), true));
        let refused = activate_with(build, &db, short).await.unwrap_err();
        assert!(refused.message.contains("Offline Mode"), "{}", refused.message);
        license::remove(&db).unwrap();
        db.set_setting("offline_mode", &json!(false)).unwrap();

        // No place left, then no answer, then its place as soon as there is one.
        let refused = activate_with(build, &db, &typed).await.unwrap_err();
        assert_eq!((refused.code, refused.message.as_str()), (ErrorCode::Conflict, "In use on 2 Macs."));
        assert_eq!(license::stored(&db).unwrap(), None);
        activate_with(build, &db, &typed).await.unwrap();
        assert_eq!(now(), (Some(typed.clone()), true));
        assert!(!refresh(build, &db).await);
        assert_eq!(now(), (Some(typed.clone()), true), "a full licence takes nothing away");
        assert!(refresh(build, &db).await);
        assert_eq!(now(), (Some(fresh.clone()), false));
        assert!(refresh(build, &db).await);

        // The short key: refused, answered with a key that is not signed, then exchanged.
        license::remove(&db).unwrap();
        assert_eq!(activate_with(build, &db, short).await.unwrap_err().message, "Not one of ours.");
        assert!(activate_with(build, &db, short).await.is_err());
        assert_eq!(license::stored(&db).unwrap(), None);
        activate_with(build, &db, &format!(" {short}\n")).await.unwrap();
        assert_eq!(now(), (Some(fresh), false));

        // A damaged signed key goes nowhere: the server above has no answer left for it.
        assert!(activate_with(build, &db, &typed[..typed.len() - 4]).await.is_err());

        let asked = asked.await.unwrap();
        let paths: Vec<&str> = asked.iter().map(|r| r.split(' ').nth(1).unwrap().rsplit('/').next().unwrap()).collect();
        assert_eq!(paths, ["activate", "activate", "activate", "activate", "refresh", "activate", "activate", "activate"]);
        assert!(asked[0].contains(&format!(r#""offline_key":"{typed}""#)));
        assert!(asked[7].contains(&format!(r#""license_key":"{short}""#)));
    }

    #[tokio::test]
    async fn a_lost_key_is_asked_for_by_email_and_the_answer_gives_nothing_away() {
        let (_, gate) = publisher();
        let (api_base, asked) = server(vec![(200, json!({ "ok": true, "message": "x" })), (500, json!({}))]).await;
        let build = Publisher { api_base, gate };
        let db = db::DidactumDb::open_in_memory().unwrap();
        db.set_setting("offline_mode", &json!(true)).unwrap();
        assert!(recover_with(build, &db, "ada@example.test").await.is_err());
        db.set_setting("offline_mode", &json!(false)).unwrap();
        for bad in ["", "ada", "ada@example", "a b@example.test", "ada@@example.test", "@example.test", "ada@.t"] {
            assert_eq!(recover_with(build, &db, bad).await.unwrap_err().code, ErrorCode::BadRequest, "{bad}");
        }
        let free = Publisher { gate: Gate { enabled: false, ..gate }, ..build };
        assert!(recover_with(free, &db, "ada@example.test").await.is_err());

        let said = recover_with(build, &db, " ada@example.test ").await.unwrap();
        assert!(said["message"].as_str().unwrap().starts_with("If a licence matches"));
        assert!(recover_with(build, &db, "ada@example.test").await.is_err());
        let asked = asked.await.unwrap();
        assert!(asked[0].starts_with("POST /v1/license/recover ") && asked[0].ends_with(r#"{"email":"ada@example.test"}"#));
    }
}
