//! What the publisher's server says about the account behind a licence. Only shown: what the app
//! unlocks is decided by the signed key alone.

use protocol::ApiError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const SETTING_KEY: &str = "license_account";
const MAX_ROWS: usize = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// Months paid for, and how many make this version the person's for good.
    pub paid_months: Option<u32>,
    pub months_to_own: Option<u32>,
    pub paused_until: Option<String>,
    pub org: Option<Org>,
    pub devices: Vec<Device>,
    pub addons: Vec<Addon>,
    pub portal_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Org {
    pub name: String,
    pub seats_used: Option<u32>,
    pub seat_limit: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: Option<String>,
    pub last_seen_at: Option<String>,
    pub current: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Addon {
    pub id: String,
    pub version_cap: Option<String>,
    pub seats: Option<u32>,
    pub expires_at: Option<String>,
    pub status: Option<String>,
}

/// A short line of plain text, or nothing.
fn words(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    let plain = !text.is_empty() && text.chars().count() <= 200 && !text.chars().any(char::is_control);
    plain.then_some(text)
}

/// Unix epoch seconds formatted as UTC RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
fn unix_to_rfc3339(secs: i64) -> Option<String> {
    if !(0..=253_402_300_799).contains(&secs) {
        return None;
    }
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (hour, minute, second) = (sod / 3_600, (sod % 3_600) / 60, sod % 60);
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    Some(format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"))
}

/// An RFC 3339 timestamp, whether the server sent an ISO string or Unix epoch seconds.
fn timestamp(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) => number.as_i64().and_then(unix_to_rfc3339),
        Value::String(text) => {
            let trimmed = text.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                trimmed.parse::<i64>().ok().and_then(unix_to_rfc3339)
            } else {
                words(value)
            }
        }
        _ => None,
    }
}

fn count(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn rows<T>(value: &Value, row: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    value.as_array().into_iter().flatten().filter_map(row).take(MAX_ROWS).collect()
}

/// A page that may be opened in the browser.
pub fn web_page(url: &str) -> Option<String> {
    let parsed = tauri::Url::parse(url.trim()).ok()?;
    let safe = parsed.scheme() == "https" && parsed.has_host() && parsed.username().is_empty() && parsed.password().is_none();
    safe.then(|| parsed.to_string())
}

/// A device's name on the server, which becomes part of an address.
pub fn is_device_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        && !id.bytes().all(|b| b == b'.')
}

impl Account {
    /// What `answer` says, or `None` from a server that says nothing about accounts. A field that
    /// makes no sense is left out alone.
    pub fn parse(answer: &Value) -> Option<Self> {
        const FIELDS: [&str; 7] = [
            "paid_months_accumulated",
            "perpetual_months_required",
            "paused_until",
            "org",
            "devices",
            "addons",
            "portal_url",
        ];
        FIELDS.iter().any(|field| answer.get(field).is_some()).then(|| Self {
            paid_months: count(&answer["paid_months_accumulated"]),
            months_to_own: count(&answer["perpetual_months_required"]).filter(|n| *n > 0),
            paused_until: timestamp(&answer["paused_until"]),
            org: words(&answer["org"]["name"]).map(|name| Org {
                name,
                seats_used: count(&answer["org"]["seats_used"]),
                seat_limit: count(&answer["org"]["seat_limit"]),
            }),
            devices: rows(&answer["devices"], |device| {
                Some(Device {
                    id: words(&device["device_id"]).filter(|id| is_device_id(id))?,
                    name: words(&device["device_name"]),
                    last_seen_at: timestamp(&device["last_seen_at"]),
                    current: device["current"].as_bool().unwrap_or(false),
                })
            }),
            addons: rows(&answer["addons"], |addon| {
                Some(Addon {
                    id: words(&addon["id"])?,
                    version_cap: words(&addon["version_cap"]),
                    seats: count(&addon["seats"]),
                    expires_at: timestamp(&addon["expires_at"]),
                    status: words(&addon["status"]),
                })
            }),
            portal_url: answer["portal_url"].as_str().and_then(web_page),
        })
    }
}

pub fn stored(db: &db::DidactumDb) -> Result<Option<Account>, ApiError> {
    Ok(db.get_setting(SETTING_KEY)?.and_then(|v| serde_json::from_value(v).ok()))
}

pub fn keep(db: &db::DidactumDb, account: Option<&Account>) -> Result<(), ApiError> {
    Ok(db.set_setting(SETTING_KEY, &serde_json::to_value(account).unwrap_or_default())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn what_makes_no_sense_is_left_out_and_the_rest_is_kept() {
        assert_eq!(Account::parse(&json!({ "offline_key": null })), None);
        let account = Account::parse(&json!({
            "paid_months_accumulated": 7,
            "perpetual_months_required": 12,
            "paused_until": null,
            "org": { "name": "Ada & Co", "seats_used": 4, "seat_limit": 10 },
            "devices": [
                { "device_id": "a1", "device_name": "Studio", "last_seen_at": "2027-01-02T03:04:05Z", "current": true },
                { "device_id": "../../admin", "device_name": "x" },
                { "device_name": "no id" },
            ],
            "addons": "none",
            "portal_url": "https://example.test/account",
        }))
        .unwrap();
        assert_eq!((account.paid_months, account.months_to_own, account.devices.len()), (Some(7), Some(12), 1));
        assert_eq!(account.org.unwrap().seat_limit, Some(10));
        assert_eq!(account.portal_url.as_deref(), Some("https://example.test/account"));
    }

    #[test]
    fn numeric_unix_second_timestamps_become_rfc3339() {
        let account = Account::parse(&json!({
            "paused_until": 1767225600,
            "devices": [
                { "device_id": "a1", "device_name": "Studio", "last_seen_at": 1709210096, "current": false },
                { "device_id": "a2", "device_name": "Air", "last_seen_at": "1767225600", "current": false },
                { "device_id": "a3", "device_name": "Mini", "last_seen_at": -5, "current": false },
            ],
            "addons": [
                { "id": "pack", "expires_at": 1767225600, "status": "active" },
            ],
        }))
        .unwrap();
        assert_eq!(account.paused_until.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(account.devices[0].last_seen_at.as_deref(), Some("2024-02-29T12:34:56Z"));
        assert_eq!(account.devices[1].last_seen_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(account.devices[2].last_seen_at, None);
        assert_eq!(account.addons[0].expires_at.as_deref(), Some("2026-01-01T00:00:00Z"));
    }

    #[test]
    fn only_a_plain_https_page_is_ever_opened() {
        for bad in ["http://example.test", "file:///etc/passwd", "javascript:alert(1)", "https://a:b@example.test", "-a Calculator", ""] {
            assert_eq!(web_page(bad), None, "{bad}");
        }
    }
}
