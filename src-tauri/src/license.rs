//! Offline Ed25519 licence keys, for brands that set `license_enabled` in `brand.toml`.
//!
//! A key is `<tag>.<payload>.<signature>`: the tag two to six capitals and the format version
//! (`AB1`), both parts unpadded base64url. The signature is over `<tag>.<payload>` as written,
//! so nothing else the publisher signs with this key can pass for a licence. The key alone decides:
//! a server only gives this Mac its
//! place, a newer key, or one for the short key an account shows (see `license_server`).
//!
//! Without a licence gate (`license_enabled = false`) every call answers `AlwaysUnlocked`.
//! With one: fourteen days with everything, then chat on Fast and Balanced models and one
//! coding agent stay free for good. A paid key unlocks the rest, and a lapsed one keeps every
//! version up to its `perpetual_fallback_version` unlocked forever.

use std::cmp::Ordering;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use protocol::clock::now_secs;
use protocol::version::{compare_versions, is_version};
use protocol::{ApiError, ErrorCode, ModelTier};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::license_account::{self, Account};

pub const TRIAL_DAYS: i64 = 14;
/// Coding agents the free tier keeps connected.
pub const FREE_AGENTS: usize = 1;
const DAY: i64 = 86_400;

const SETTING_KEY: &str = "license_key";
/// Whether the publisher's server has yet to hear that this Mac uses the key.
const SETTING_PENDING_ENROLL: &str = "license_pending_enroll";
const SETTING_TRIAL_STARTED: &str = "license_trial_started";
/// The latest time seen, so winding the clock back does not restart a trial or a term.
const SETTING_SEEN: &str = "license_seen_at";

/// What the build was configured with.
#[derive(Debug, Clone, Copy)]
pub struct Gate {
    pub enabled: bool,
    pub public_key_b64: &'static str,
    /// The one tag taken, or empty for any well-formed one.
    pub prefix: &'static str,
}

impl Gate {
    pub const BUILD: Self = Self {
        enabled: protocol::product::LICENSE_ENABLED,
        public_key_b64: protocol::product::LICENSE_PUBLIC_KEY_B64,
        prefix: protocol::product::LICENSE_PREFIX,
    };
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Payload {
    #[serde(default)]
    pub id: String,
    pub plan: String,
    /// Last day of the paid term, `YYYY-MM-DD`; absent for a key that never lapses.
    #[serde(default, alias = "updates_until")]
    pub expires: Option<String>,
    /// Versions up to this one stay unlocked after the term, for good.
    #[serde(default)]
    pub perpetual_fallback_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LicenseState {
    /// This build has no licence gate.
    AlwaysUnlocked,
    Trial,
    Licensed,
    /// The term ended, and this version is owned.
    Owned,
    Free,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LicenseStatus {
    pub state: LicenseState,
    pub unlocked: bool,
    pub plan: Option<String>,
    /// Left in the trial.
    pub days_left: Option<i64>,
    pub expires: Option<String>,
    pub fallback_version: Option<String>,
    /// What the server last said about the account.
    pub account: Option<Account>,
}

impl LicenseStatus {
    fn of(state: LicenseState) -> Self {
        Self {
            state,
            unlocked: state != LicenseState::Free,
            plan: None,
            days_left: None,
            expires: None,
            fallback_version: None,
            account: None,
        }
    }

    fn keyed(state: LicenseState, payload: &Payload) -> Self {
        Self {
            plan: Some(payload.plan.clone()),
            expires: payload.expires.clone(),
            fallback_version: payload.perpetual_fallback_version.clone(),
            ..Self::of(state)
        }
    }
}

fn decode(part: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(part).ok()
}

pub(crate) fn is_tag(tag: &str, prefix: &str) -> bool {
    let well_formed = tag
        .strip_suffix('1')
        .is_some_and(|name| (2..=6).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_uppercase()));
    well_formed && (prefix.is_empty() || tag == prefix)
}

/// The payload of a key this build's publisher signed.
pub fn verify(token: &str, gate: Gate) -> Result<Payload, &'static str> {
    const MALFORMED: &str = "That isn’t a full licence key.";
    const FORGED: &str = "The signature doesn’t match. Paste the key again, exactly as sent.";
    let token: String = token.chars().filter(|c| !c.is_whitespace()).collect();
    let mut parts = token.split('.');
    let (Some(tag), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(MALFORMED);
    };
    if !is_tag(tag, gate.prefix) {
        return Err(MALFORMED);
    }
    let signed = format!("{tag}.{payload}");
    let (payload, signature) = (decode(payload).ok_or(MALFORMED)?, decode(signature).ok_or(MALFORMED)?);
    let key = STANDARD.decode(gate.public_key_b64).map_err(|_| FORGED)?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(signed.as_bytes(), &signature)
        .map_err(|_| FORGED)?;
    let parsed: Payload = serde_json::from_slice(&payload).map_err(|_| MALFORMED)?;
    if parsed.expires.as_deref().is_some_and(|d| day_number(d).is_none())
        || parsed.perpetual_fallback_version.as_deref().is_some_and(|v| !is_version(v))
    {
        return Err(MALFORMED);
    }
    Ok(parsed)
}

/// Days since 1970-01-01 of a `YYYY-MM-DD` date that is on the calendar.
fn day_number(date: &str) -> Option<i64> {
    let bytes = date.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(at, b)| if at == 4 || at == 7 { *b == b'-' } else { b.is_ascii_digit() });
    if !shaped {
        return None;
    }
    let number = |range: std::ops::Range<usize>| date[range].parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(2020..=2200).contains(&year) || !(1..=last).contains(&day) {
        return None;
    }
    // Howard Hinnant's days-from-civil.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Whether `version` is covered by owning `fallback`: `1.8` covers every `1.8.x`.
fn covers(fallback: &str, version: &str) -> bool {
    let parts = fallback.split('.').count();
    let version: Vec<&str> = version.split(['-', '+']).next().unwrap_or_default().split('.').take(parts).collect();
    compare_versions(&version.join("."), fallback) != Ordering::Greater
}

pub fn evaluate(gate: Gate, token: Option<&str>, trial_started: i64, now: i64, version: &str) -> LicenseStatus {
    if !gate.enabled {
        return LicenseStatus::of(LicenseState::AlwaysUnlocked);
    }
    let payload = token.and_then(|t| verify(t, gate).ok());
    let trial_left = (trial_started + TRIAL_DAYS * DAY - now + DAY - 1).div_euclid(DAY);
    let trial = (trial_left > 0).then(|| LicenseStatus {
        days_left: Some(trial_left.min(TRIAL_DAYS)),
        ..LicenseStatus::of(LicenseState::Trial)
    });
    let Some(payload) = payload else {
        return trial.unwrap_or_else(|| LicenseStatus::of(LicenseState::Free));
    };
    let current = payload
        .expires
        .as_deref()
        .and_then(day_number)
        .is_none_or(|last| now.div_euclid(DAY) <= last);
    if current {
        LicenseStatus::keyed(LicenseState::Licensed, &payload)
    } else if payload.perpetual_fallback_version.as_deref().is_some_and(|f| covers(f, version)) {
        LicenseStatus::keyed(LicenseState::Owned, &payload)
    } else {
        trial.unwrap_or_else(|| LicenseStatus::keyed(LicenseState::Free, &payload))
    }
}

/* ---------------- this Mac ---------------- */

fn stored_i64(db: &db::DidactumDb, key: &str) -> Result<Option<i64>, ApiError> {
    Ok(db.get_setting(key)?.and_then(|v| v.as_i64()))
}

/// The licence as it stands now. Reads and stamps the machine settings, so call it off the
/// async workers.
pub fn status_at(db: &db::DidactumDb, gate: Gate, now: i64, version: &str) -> Result<LicenseStatus, ApiError> {
    if !gate.enabled {
        return Ok(LicenseStatus::of(LicenseState::AlwaysUnlocked));
    }
    let now = match stored_i64(db, SETTING_SEEN)? {
        Some(seen) if seen >= now => seen,
        _ => {
            db.set_setting(SETTING_SEEN, &Value::from(now))?;
            now
        }
    };
    let started = match stored_i64(db, SETTING_TRIAL_STARTED)? {
        Some(started) => started,
        None => {
            db.set_setting(SETTING_TRIAL_STARTED, &Value::from(now))?;
            now
        }
    };
    let token = stored(db)?;
    let account = if token.is_some() { license_account::stored(db)? } else { None };
    Ok(LicenseStatus { account, ..evaluate(gate, token.as_deref(), started, now, version) })
}

pub fn status(db: &db::DidactumDb) -> Result<LicenseStatus, ApiError> {
    status_at(db, Gate::BUILD, now_secs(), env!("CARGO_PKG_VERSION"))
}

/// Keep `token`, refusing one that is not ours.
pub fn activate(db: &db::DidactumDb, gate: Gate, token: &str) -> Result<(), ApiError> {
    if !gate.enabled {
        return Err(ApiError::bad_request("This app needs no licence key."));
    }
    verify(token, gate).map_err(ApiError::bad_request)?;
    Ok(db.set_setting(SETTING_KEY, &Value::from(token.trim()))?)
}

/// Whether the server has not said yet that this Mac has a place on its licence. A key from before
/// that was asked counts as one it has not heard of.
pub(crate) fn pending_enroll(db: &db::DidactumDb) -> Result<bool, ApiError> {
    Ok(db.get_setting(SETTING_PENDING_ENROLL)?.and_then(|v| v.as_bool()).unwrap_or(true))
}

pub(crate) fn set_pending_enroll(db: &db::DidactumDb, pending: bool) -> Result<(), ApiError> {
    Ok(db.set_setting(SETTING_PENDING_ENROLL, &Value::from(pending))?)
}

/// The key on this Mac.
pub(crate) fn stored(db: &db::DidactumDb) -> Result<Option<String>, ApiError> {
    Ok(db.get_setting(SETTING_KEY)?.and_then(|v| v.as_str().map(str::to_string)))
}

/// The last day a key covers; a key without one never lapses.
fn last_day(payload: &Payload) -> i64 {
    payload.expires.as_deref().and_then(day_number).unwrap_or(i64::MAX)
}

/// Whole days until the stored key's term ends, or `None` when it has none.
pub(crate) fn days_left(db: &db::DidactumDb, gate: Gate, now: i64) -> Option<i64> {
    let payload = verify(&stored(db).ok()??, gate).ok()?;
    payload.expires.as_deref().and_then(day_number).map(|last| last - now.div_euclid(DAY))
}

/// Put `fresh` in the place of `held`, unless it is worth less or the person has changed the key
/// meanwhile. Whether it was kept.
pub(crate) fn renew(db: &db::DidactumDb, gate: Gate, held: &str, fresh: &str) -> Result<bool, ApiError> {
    let new = verify(fresh, gate).map_err(ApiError::bad_request)?;
    if let Ok(old) = verify(held, gate) {
        let owned = |p: &Payload| p.perpetual_fallback_version.clone();
        let owns_less = match (owned(&old), owned(&new)) {
            (Some(old), Some(new)) => compare_versions(&new, &old).is_lt(),
            (Some(_), None) => last_day(&new) != i64::MAX,
            (None, _) => false,
        };
        if last_day(&new) < last_day(&old) || owns_less {
            return Ok(false);
        }
    }
    if fresh == held || stored(db)?.as_deref() != Some(held) {
        return Ok(false);
    }
    activate(db, gate, fresh).map(|()| true)
}

pub fn remove(db: &db::DidactumDb) -> Result<(), ApiError> {
    db.set_setting(SETTING_PENDING_ENROLL, &Value::Null)?;
    license_account::keep(db, None)?;
    Ok(db.set_setting(SETTING_KEY, &Value::Null)?)
}

fn locked(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Forbidden, message)
}

/// Smart and Genius are part of the paid plan.
pub fn check_tier(status: &LicenseStatus, tier: Option<ModelTier>) -> Result<(), ApiError> {
    match tier {
        Some(ModelTier::Smart | ModelTier::Genius) if !status.unlocked => {
            Err(locked("Smart and Genius need a licence. Fast and Balanced stay free."))
        }
        _ => Ok(()),
    }
}

/// `others` is how many agents are already connected, not counting the one being turned on.
pub fn check_agents(status: &LicenseStatus, others: usize) -> Result<(), ApiError> {
    if !status.unlocked && others >= FREE_AGENTS {
        return Err(locked("One coding agent is free. A licence connects the rest."));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    pub(crate) fn publisher() -> (Ed25519KeyPair, Gate) {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let key: &'static str = Box::leak(STANDARD.encode(pair.public_key().as_ref()).into_boxed_str());
        (pair, Gate { enabled: true, public_key_b64: key, prefix: "" })
    }

    pub(crate) fn key(pair: &Ed25519KeyPair, payload: &str) -> String {
        let signed = format!("ACME1.{}", URL_SAFE_NO_PAD.encode(payload));
        let signature = URL_SAFE_NO_PAD.encode(pair.sign(signed.as_bytes()).as_ref());
        format!("{signed}.{signature}")
    }

    fn at(date: &str) -> i64 {
        day_number(date).unwrap() * DAY + 3600
    }

    #[test]
    fn only_the_publishers_signature_is_accepted() {
        let (pair, gate) = publisher();
        let token = key(&pair, r#"{"plan":"personal"}"#);
        assert_eq!(verify(&token, gate).unwrap().plan, "personal");
        // Pasted with a line break.
        assert!(verify(&format!("{}\n{}", &token[..20], &token[20..]), gate).is_ok());

        let other = Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap();
        let forged = key(&other, r#"{"plan":"personal"}"#);
        let swapped = {
            let mut parts: Vec<&str> = token.split('.').collect();
            let edited = URL_SAFE_NO_PAD.encode(r#"{"plan":"enterprise"}"#);
            parts[1] = &edited;
            parts.join(".")
        };
        // The same signature under another tag, and one over the bare payload.
        let retagged = token.replacen("ACME1", "OTHER1", 1);
        let bare = {
            let payload = r#"{"plan":"personal"}"#;
            let signature = pair.sign(payload.as_bytes());
            format!("ACME1.{}.{}", URL_SAFE_NO_PAD.encode(payload), URL_SAFE_NO_PAD.encode(signature.as_ref()))
        };
        for bad in [forged.as_str(), &swapped, &retagged, &bare, "ACME1.abc", "ACME2.a.b", ""] {
            assert!(verify(bad, gate).is_err(), "{bad}");
        }
        assert!(verify(&token, Gate { prefix: "ACME1", ..gate }).is_ok());
        assert!(verify(&token, Gate { prefix: "OTHER1", ..gate }).is_err());
    }

    #[test]
    fn a_signed_key_with_an_impossible_date_or_version_is_refused() {
        let (pair, gate) = publisher();
        for (term, good) in [
            (r#""updates_until":"2028-02-29""#, true),
            (r#""updates_until":"2027-02-29""#, false),
            (r#""updates_until":"2027-02-31""#, false),
            (r#""updates_until":"2027-13-01""#, false),
            (r#""updates_until":"9999-12-31""#, false),
            (r#""updates_until":"2027-1-1""#, false),
            (r#""perpetual_fallback_version":"1.8""#, true),
            (r#""perpetual_fallback_version":"""#, false),
            (r#""perpetual_fallback_version":"all""#, false),
        ] {
            let token = key(&pair, &format!(r#"{{"plan":"pro",{term}}}"#));
            assert_eq!(verify(&token, gate).is_ok(), good, "{term}");
        }
    }

    #[test]
    fn trial_then_free_then_licensed_and_owned_for_good() {
        let (pair, gate) = publisher();
        let start = at("2027-01-01");
        let state = |token: Option<&str>, now: &str, version: &str| evaluate(gate, token, start, at(now), version);

        let trial = state(None, "2027-01-04", "1.6.3");
        assert_eq!((trial.state, trial.days_left), (LicenseState::Trial, Some(11)));
        let free = state(None, "2027-01-15", "1.6.3");
        assert!(free.state == LicenseState::Free && !free.unlocked);

        let token = key(&pair, r#"{"plan":"pro","updates_until":"2027-12-31","perpetual_fallback_version":"1.8"}"#);
        let token = Some(token.as_str());
        assert_eq!(state(token, "2027-12-31", "2.0.0").state, LicenseState::Licensed);
        // Lapsed: the versions that were paid for stay whole, newer ones fall back to free.
        assert_eq!(state(token, "2031-01-01", "1.8.9").state, LicenseState::Owned);
        assert_eq!(state(token, "2031-01-01", "1.6.3").state, LicenseState::Owned);
        assert_eq!(state(token, "2031-01-01", "1.9.0").state, LicenseState::Free);

        let off = Gate { enabled: false, ..gate };
        assert_eq!(evaluate(off, None, start, at("2040-01-01"), "1.0").state, LicenseState::AlwaysUnlocked);
    }

    #[test]
    fn winding_the_clock_back_does_not_restart_the_trial() {
        let (_, gate) = publisher();
        let db = db::DidactumDb::open_in_memory().unwrap();
        assert_eq!(status_at(&db, gate, at("2027-01-01"), "1.0").unwrap().state, LicenseState::Trial);
        assert_eq!(status_at(&db, gate, at("2027-03-01"), "1.0").unwrap().state, LicenseState::Free);
        assert_eq!(status_at(&db, gate, at("2027-01-02"), "1.0").unwrap().state, LicenseState::Free);
        assert!(activate(&db, gate, "ACME1.e30.e30").is_err());
    }

    #[test]
    fn free_keeps_fast_balanced_and_one_agent() {
        let free = LicenseStatus::of(LicenseState::Free);
        assert!(check_tier(&free, Some(ModelTier::Balanced)).is_ok());
        assert!(check_tier(&free, None).is_ok());
        assert!(check_tier(&free, Some(ModelTier::Smart)).is_err());
        assert!(check_agents(&free, 0).is_ok() && check_agents(&free, 1).is_err());
        let open = LicenseStatus::of(LicenseState::AlwaysUnlocked);
        assert!(check_tier(&open, Some(ModelTier::Genius)).is_ok() && check_agents(&open, 10).is_ok());
    }
}
