//! A licence and the publisher's server, for brands that name an `api_base`.
//!
//! The key on this Mac is enough by itself: without an answer nothing changes. A key that comes
//! back is checked exactly as one that is typed in, and kept only if it is worth as much. Only the
//! short key an account shows needs the server, which gives the signed one for it.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use local_engine::remote::refusal;
use protocol::clock::now_secs;
use protocol::{ApiError, ErrorCode};
use serde_json::{json, Value};

use crate::device_id::{self, device_id};
use crate::license::{self, Gate};
use crate::license_account::{self, is_device_id, Account};
use crate::state::{AppEvent, AppState};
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
        may_ask.then(|| format!("{base}/v1/{action}"))
    }

    /// The stored key and what to send about it, or `None` where nothing may be asked.
    fn request(self, db: &db::DidactumDb, action: &str) -> Result<Option<(String, String, Value)>, ApiError> {
        let Some((url, key)) = self.url(db, &format!("license/{action}")).zip(license::stored(db)?) else {
            return Ok(None);
        };
        let mut body = json!({ "offline_key": key, "device_id": device_id(db, device_id::LICENSE)? });
        if matches!(action, "activate" | "refresh") {
            body["device_name"] = json!(crate::cast::computer_name());
        }
        Ok(Some((key, url, body)))
    }
}

fn failed(error: tokio::task::JoinError) -> ApiError {
    ApiError::internal(format!("background task failed: {error}"))
}

/// Take the key a person typed: a signed one, or the short one their account shows.
pub async fn activate(state: &Arc<AppState>, typed: &str) -> Result<(), ApiError> {
    take(BUILD, &state.machine_db, typed).await
}

/// A key, or an invite to a team: its link, or the code in it.
async fn take(publisher: Publisher<'static>, db: &db::DidactumDb, typed: &str) -> Result<(), ApiError> {
    if let Some(code) = tauri::Url::parse(typed.trim()).ok().as_ref().and_then(invite) {
        return join(publisher, db, &code).await;
    }
    let refused = match activate_with(publisher, db, typed).await {
        // Not a licence this server knows. It may still be an invite.
        Err(error) if error.code == ErrorCode::BadRequest && !typed.contains('.') && is_code(typed.trim()) => error,
        done => {
            if done.is_ok() {
                refresh(publisher, db).await;
            }
            return done;
        }
    };
    join(publisher, db, typed.trim()).await.map_err(|invite_err| {
        // Keep the licence refusal only when the code was not an invite either;
        // surface meaningful invite errors (expired, seats full, Offline Mode, server failure).
        if invite_err.code == ErrorCode::NotFound {
            refused
        } else {
            invite_err
        }
    })
}

/// An invite is a short code or a signed token: nothing in either needs escaping.
fn is_code(text: &str) -> bool {
    (6..=2_048).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~+/=".contains(&b))
}

/// A signed key (`<tag>.<payload>.<signature>`) or the short one an account shows. Whether it
/// opens anything is for activation to say.
fn is_key(text: &str) -> bool {
    let part = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    match text.split('.').collect::<Vec<_>>()[..] {
        [short] => (8..=64).contains(&short.len()) && short.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        [tag, payload, signature] => text.len() <= 2_048 && license::is_tag(tag, "") && part(payload) && part(signature),
        _ => false,
    }
}

/// What a clicked `<slug>://` link carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// `<slug>://enroll?token=<code>`: a place in a team.
    Enroll(String),
    /// `<slug>://activate?key=<key>`: a key just bought.
    Activate(String),
}

pub fn link(url: &tauri::Url) -> Option<Link> {
    if url.scheme() != protocol::brand::SLUG || !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return None;
    }
    // `slug://activate?…`, or `slug:///activate?…`: nothing else before the query.
    let action = match url.host_str().filter(|host| !host.is_empty()) {
        Some(host) if url.path().trim_matches('/').is_empty() => host,
        Some(_) => return None,
        None => url.path().trim_matches('/'),
    };
    let value = |wanted: &str| url.query_pairs().find(|(name, _)| name == wanted).map(|(_, value)| value.into_owned());
    match action {
        "enroll" => value("token").filter(|code| is_code(code)).map(Link::Enroll),
        "activate" => value("key").filter(|key| is_key(key)).map(Link::Activate),
        _ => None,
    }
}

/// The code of an invite link.
fn invite(url: &tauri::Url) -> Option<String> {
    match link(url)? {
        Link::Enroll(code) => Some(code),
        Link::Activate(_) => None,
    }
}

/// A link that was clicked. What came of it is kept until the page takes it, as a link can open
/// the app before the page listens.
pub async fn follow(state: &Arc<AppState>, link: Link) {
    if !Gate::BUILD.enabled {
        return;
    }
    let (code, error) = follow_with(BUILD, &state.machine_db, link).await;
    *state.license_link.lock().unwrap_or_else(PoisonError::into_inner) = Some(json!({ "code": code, "error": error }));
    state.emit(AppEvent::LicenseInvite { code, error });
}

/// What came of the last link, once.
pub fn take_followed(state: &AppState) -> Value {
    state.license_link.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or(Value::Null)
}

/// Any page can hold a link, so one never takes the place of a licence that is already here. The
/// answer is what the person is shown: a code or key that waits for their yes, and what went wrong.
async fn follow_with(publisher: Publisher<'static>, db: &db::DidactumDb, link: Link) -> (Option<String>, Option<String>) {
    // One at a time: two links opened together must not both find no licence.
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _held = ONE_AT_A_TIME.lock().await;
    let reading = db.clone();
    let held = tokio::task::spawn_blocking(move || license::stored(&reading)).await;
    let (Link::Enroll(carried) | Link::Activate(carried)) = &link;
    if !matches!(held, Ok(Ok(None))) {
        return (Some(carried.clone()), None);
    }
    let taken = match &link {
        Link::Enroll(code) => join(publisher, db, code).await,
        Link::Activate(key) => take(publisher, db, key).await,
    };
    match taken {
        Ok(()) => (None, None),
        Err(error) => (Some(carried.clone()), Some(error.message)),
    }
}

/// Take a seat in a team, and keep the licence that comes with it.
async fn join(publisher: Publisher<'static>, db: &db::DidactumDb, code: &str) -> Result<(), ApiError> {
    const UNREACHED: &str = "The licence server did not answer. Check your connection and try again.";
    let (reading, code) = (db.clone(), code.to_string());
    let asking = move || {
        let Some(url) = publisher.url(&reading, "org/invites/accept") else {
            return Ok(None);
        };
        let body = json!({
            "token_or_code": code,
            "device_id": device_id(&reading, device_id::LICENSE)?,
            "device_name": crate::cast::computer_name(),
        });
        Ok::<_, ApiError>(Some((url, body)))
    };
    let (url, body) = tokio::task::spawn_blocking(asking)
        .await
        .map_err(failed)??
        .ok_or_else(|| ApiError::unavailable("Turn off Offline Mode to join a team."))?;
    let (status, answer) = local_engine::post_for_json(&url, body, POST_TIMEOUT).await.map_err(|error| {
        tracing::info!(%error, "the licence server was not reached");
        ApiError::unavailable(UNREACHED)
    })?;
    match status {
        200..=299 => {}
        404 => {
            return Err(ApiError::not_found(refusal(&answer).unwrap_or_else(|| "That invite was not accepted.".into())));
        }
        409 => {
            return Err(ApiError::conflict(refusal(&answer).unwrap_or_else(|| "That invite was not accepted.".into())));
        }
        400..=499 => {
            return Err(ApiError::bad_request(refusal(&answer).unwrap_or_else(|| "That invite was not accepted.".into())));
        }
        _ => return Err(ApiError::unavailable(UNREACHED)),
    }
    let key = ["offline_key", "license_token", "token"]
        .iter()
        .filter_map(|field| answer[field].as_str())
        .find(|key| license::verify(key, publisher.gate).is_ok())
        .map(str::to_string)
        .ok_or_else(|| ApiError::unavailable("The licence server sent no key for this team."))?;
    let keeping = db.clone();
    tokio::task::spawn_blocking(move || {
        license::activate(&keeping, publisher.gate, &key)?;
        license::set_pending_enroll(&keeping, false)?;
        license_account::keep(&keeping, Account::parse(&answer).as_ref())
    })
    .await
    .map_err(failed)??;
    refresh(publisher, db).await;
    Ok(())
}

/// Ask how the licence and its account stand now.
pub async fn refresh_now(state: &Arc<AppState>) {
    if Gate::BUILD.enabled && !BUILD.api_base.is_empty() {
        refresh(BUILD, &state.machine_db).await;
    }
}

/// Free the place another Mac holds on the licence.
pub async fn unlink(state: &Arc<AppState>, id: &str) -> Result<(), ApiError> {
    unlink_with(BUILD, &state.machine_db, id).await
}

async fn unlink_with(publisher: Publisher<'static>, db: &db::DidactumDb, id: &str) -> Result<(), ApiError> {
    const UNREACHED: &str = "That Mac is still linked. Check your connection and try again.";
    if !is_device_id(id) {
        return Err(ApiError::bad_request("There is no such Mac on this licence."));
    }
    let (reading, action) = (db.clone(), format!("devices/{id}"));
    let asking = move || {
        let request = publisher.request(&reading, &action)?;
        Ok::<_, ApiError>((request, device_id(&reading, device_id::LICENSE)?))
    };
    let (request, this_mac) = tokio::task::spawn_blocking(asking).await.map_err(failed)??;
    if id == this_mac {
        return deactivate_with(publisher, db).await;
    }
    let (_, url, body) = request.ok_or_else(|| ApiError::unavailable("Turn off Offline Mode to unlink a Mac."))?;
    let answer = local_engine::delete_for_json(&url, body, POST_TIMEOUT).await;
    match answer {
        // Gone already is gone.
        Ok((200..=299 | 404, _)) => {}
        Ok((status, answer)) => {
            tracing::info!(status, "a Mac was not unlinked");
            return Err(ApiError::unavailable(refusal(&answer).unwrap_or_else(|| UNREACHED.into())));
        }
        Err(error) => {
            tracing::info!(%error, "a Mac was not unlinked");
            return Err(ApiError::unavailable(UNREACHED));
        }
    }
    let (writing, id) = (db.clone(), id.to_string());
    tokio::task::spawn_blocking(move || {
        let Some(mut account) = license_account::stored(&writing)? else {
            return Ok(());
        };
        account.devices.retain(|device| device.id != id);
        license_account::keep(&writing, Some(&account))
    })
    .await
    .map_err(failed)?
}

/// Open the page where the plan, the Macs and the seats are managed.
pub async fn open_portal(state: &Arc<AppState>) -> Result<(), ApiError> {
    let db = state.machine_db.clone();
    let account = tokio::task::spawn_blocking(move || license_account::stored(&db)).await.map_err(failed)??;
    let page = account
        .and_then(|account| account.portal_url)
        .or_else(|| license_account::web_page(protocol::product::PORTAL_URL))
        .ok_or_else(|| ApiError::not_found("This app has no account page."))?;
    let opened = tokio::process::Command::new("/usr/bin/open").arg(page).status().await;
    if opened.is_ok_and(|status| status.success()) {
        Ok(())
    } else {
        Err(ApiError::unavailable("The browser did not open."))
    }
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
    let asking = move || {
        Ok::<_, ApiError>((
            publisher.url(&reading, "license/activate"),
            device_id(&reading, device_id::LICENSE)?,
            crate::cast::computer_name(),
        ))
    };
    let (url, device, device_name) = tokio::task::spawn_blocking(asking).await.map_err(failed)??;
    let Some(url) = url else {
        return match signed {
            true => keep(typed, true).await,
            false if !gate.enabled => keep(typed, true).await,
            false => Err(ApiError::unavailable("This key is checked online once. Turn off Offline Mode, then activate it.")),
        };
    };
    let kind = if signed { "offline_key" } else { "license_key" };
    let body = json!({ kind: typed, "device_id": device, "device_name": device_name });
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
    let url = tokio::task::spawn_blocking(move || publisher.url(&reading, "license/recover")).await.map_err(failed)?;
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
    if let Some(account) = Account::parse(&answer) {
        let (db, sent) = (db.clone(), sent.clone());
        let kept = tokio::task::spawn_blocking(move || match license::stored(&db)? {
            Some(held) if held == sent => license_account::keep(&db, Some(&account)),
            _ => Ok(()),
        });
        if !matches!(kept.await, Ok(Ok(()))) {
            tracing::warn!("what the server says about the account was not kept");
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

    #[test]
    fn only_this_apps_own_links_carry_an_invite_or_a_key() {
        let slug = protocol::brand::SLUG;
        let read = |url: &str| link(&tauri::Url::parse(&url.replace("{slug}", slug)).unwrap());
        let enroll = |code: &str| Some(Link::Enroll(code.into()));
        let activate = |key: &str| Some(Link::Activate(key.into()));
        assert_eq!(read("{slug}://enroll?token=abc123"), enroll("abc123"));
        assert_eq!(read("{slug}:///enroll/?a=b&token=a.b_c-d"), enroll("a.b_c-d"));
        assert_eq!(read("{slug}://activate?key=ACME1.abc.def"), activate("ACME1.abc.def"));
        assert_eq!(read("{slug}://activate?key=AC-7Q2M-K4XR-91TD"), activate("AC-7Q2M-K4XR-91TD"));
        let oversized = format!("{{slug}}://activate?key=ACME1.{}.def", "a".repeat(2_048));
        let long_short = format!("{{slug}}://activate?key={}", "a".repeat(65));
        for other in [
            "other://activate?key=ACME1.abc.def",
            "{slug}://open?key=ACME1.abc.def",
            "{slug}://open/activate?key=ACME1.abc.def",
            "{slug}://activate/more?key=ACME1.abc.def",
            "{slug}://activate?token=ACME1.abc.def",
            "{slug}://enroll?key=ACME1.abc.def",
            "{slug}://enroll?token=",
            "{slug}://enroll?token=a%0Ab%20cdefg",
            "{slug}://activate",
            "{slug}://activate?key=",
            "{slug}://activate?key=short",
            "{slug}://activate?key=ACME1.abc",
            "{slug}://activate?key=ACME1..def",
            "{slug}://activate?key=acme1.abc.def",
            "{slug}://activate?key=ACME1.abc.def%0A",
            "{slug}://activate?key=ACME1.ab%20c.def",
            "{slug}://activate?key=ACME-7Q2M%00K4XR",
            &oversized,
            &long_short,
        ] {
            assert_eq!(read(other), None, "{other}");
        }
    }

    #[tokio::test]
    async fn a_link_activates_a_bare_mac_and_never_replaces_a_licence() {
        let (pair, gate) = publisher();
        let signed = |plan: &str| key(&pair, &format!(r#"{{"plan":"{plan}"}}"#));
        let (mine, theirs) = (signed("pro"), signed("team"));
        // No server to ask: the signature alone decides.
        let build = Publisher { api_base: "", gate };
        let db = db::DidactumDb::open_in_memory().unwrap();

        let (code, error) = follow_with(build, &db, Link::Activate("ACME1.abc.def".into())).await;
        assert!(code.as_deref() == Some("ACME1.abc.def") && error.is_some(), "a forged key is shown, not kept");
        assert_eq!(license::stored(&db).unwrap(), None);

        // Two at once: the first is taken, the second waits for a yes.
        let both = tokio::join!(
            follow_with(build, &db, Link::Activate(mine.clone())),
            follow_with(build, &db, Link::Activate(theirs.clone())),
        );
        assert_eq!(both, ((None, None), (Some(theirs.clone()), None)));
        for link in [Link::Activate(theirs.clone()), Link::Enroll("inv-7Q2M-K4XR".into())] {
            let (Link::Enroll(carried) | Link::Activate(carried)) = link.clone();
            assert_eq!(follow_with(build, &db, link).await, (Some(carried), None));
        }
        assert_eq!(license::stored(&db).unwrap(), Some(mine));
    }

    #[tokio::test]
    async fn an_invite_brings_its_licence_and_another_mac_can_be_unlinked() {
        let (pair, gate) = publisher();
        let team = key(&pair, r#"{"plan":"team","updates_until":"2028-06-30"}"#);
        let account = json!({
            "org": { "name": "Ada & Co", "seats_used": 2, "seat_limit": 5 },
            "devices": [{ "device_id": "here", "current": true }, { "device_id": "old-mac" }],
        });
        let unknown = json!({ "error": { "message": "Not one of ours." } });
        let (api_base, asked) = server(vec![
            (410, json!({ "error": { "message": "This invite has ended." } })),
            (200, json!({ "offline_key": "ACME1.e30.e30" })),
            (404, unknown.clone()),
            (200, json!({ "token": "session", "offline_key": team })),
            (200, account),
            (500, json!({})),
            (200, json!({})),
        ])
        .await;
        let build = Publisher { api_base, gate };
        let db = db::DidactumDb::open_in_memory().unwrap();
        db.set_setting("offline_mode", &json!(false)).unwrap();

        // Refused, then answered with a key nobody signed: nothing is kept.
        assert_eq!(join(build, &db, "inv-7Q2M-K4XR").await.unwrap_err().message, "This invite has ended.");
        assert!(join(build, &db, "inv-7Q2M-K4XR").await.is_err());
        assert_eq!(license::stored(&db).unwrap(), None);

        // Typed where a key goes, the code still works.
        take(build, &db, " inv-7Q2M-K4XR ").await.unwrap();
        assert_eq!(license::stored(&db).unwrap().as_ref(), Some(&team));
        let now = || license_account::stored(&db).unwrap().unwrap();
        assert_eq!((now().org.unwrap().seats_used, now().devices.len()), (Some(2), 2));

        assert!(unlink_with(build, &db, "../recover").await.is_err());
        assert!(unlink_with(build, &db, "old-mac").await.is_err());
        assert_eq!(now().devices.len(), 2);
        unlink_with(build, &db, "old-mac").await.unwrap();
        assert_eq!(now().devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["here"]);

        let asked = asked.await.unwrap();
        let lines: Vec<&str> = asked.iter().map(|r| r.split(" HTTP").next().unwrap()).collect();
        let accept = "POST /v1/org/invites/accept";
        assert_eq!(lines[..3], [accept, accept, "POST /v1/license/activate"]);
        assert_eq!(lines[3..5], [accept, "POST /v1/license/refresh"]);
        assert_eq!(lines[5..], ["DELETE /v1/license/devices/old-mac"; 2]);
        assert!(asked[0].contains(r#""token_or_code":"inv-7Q2M-K4XR""#) && asked[0].contains(r#""device_id":"#));
        assert!(asked[2].contains(r#""device_name":"#), "activate sends device_name: {}", asked[2]);
        assert!(asked[4].contains(r#""device_name":"#), "refresh sends device_name: {}", asked[4]);
        let this_mac = device_id(&db, device_id::LICENSE).unwrap();
        assert!(
            asked[5].contains(&format!(r#""offline_key":"{team}""#)) && asked[5].contains(&format!(r#""device_id":"{this_mac}""#)),
            "unlink sends offline_key + device_id: {}",
            asked[5]
        );

        license::remove(&db).unwrap();
        assert_eq!(license_account::stored(&db).unwrap(), None);
    }

    #[tokio::test]
    async fn invite_errors_are_not_masked_by_license_activate_404() {
        let (_, gate) = publisher();
        let unknown_license = json!({ "error": { "message": "Unknown licence key." } });
        let (api_base, asked) = server(vec![
            (404, unknown_license.clone()),
            (410, json!({ "error": { "message": "This invite has expired." } })),
            (404, unknown_license.clone()),
            (409, json!({ "error": { "message": "All seats in this team are full." } })),
            (404, unknown_license),
            (404, json!({ "error": { "message": "Invite not found." } })),
        ])
        .await;
        let build = Publisher { api_base, gate };
        let db = db::DidactumDb::open_in_memory().unwrap();
        db.set_setting("offline_mode", &json!(false)).unwrap();

        let expired = take(build, &db, "inv-expired-123").await.unwrap_err();
        assert_eq!((expired.code, expired.message.as_str()), (ErrorCode::BadRequest, "This invite has expired."));

        let full = take(build, &db, "inv-full-123").await.unwrap_err();
        assert_eq!((full.code, full.message.as_str()), (ErrorCode::Conflict, "All seats in this team are full."));

        // Unknown to both endpoints keeps the licence refusal.
        let bogus = take(build, &db, "not-either-123").await.unwrap_err();
        assert_eq!((bogus.code, bogus.message.as_str()), (ErrorCode::BadRequest, "Unknown licence key."));

        // Short 6-char invite code in Offline Mode surfaces the invite Offline Mode error.
        db.set_setting("offline_mode", &json!(true)).unwrap();
        let offline = take(build, &db, "INV123").await.unwrap_err();
        assert_eq!(offline.code, ErrorCode::Unavailable);
        assert!(offline.message.contains("Offline Mode"), "{}", offline.message);

        let _ = asked.await.unwrap();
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
