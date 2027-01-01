//! Names for this Mac that say nothing about it.
//!
//! One random secret is made on first use and never leaves. Each purpose gets its own digest of
//! it, so a benchmark cannot be matched to a licence, and neither to the hardware.

use protocol::ApiError;
use ring::hmac;
use serde_json::Value;

pub const BENCHMARK: &str = "hardware-bench";
pub const LICENSE: &str = "license-device";

const SETTING_SECRET: &str = "anonymous_device_secret";

/// 64 hex digits, the same for `purpose` for as long as this Mac keeps its settings.
pub fn device_id(db: &db::DidactumDb, purpose: &str) -> Result<String, ApiError> {
    // Two first uses at once must agree on the secret.
    static FIRST_USE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = FIRST_USE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let stored = db.get_setting(SETTING_SECRET)?.and_then(|v| hex::decode(v.as_str()?).ok());
    let secret = match stored.filter(|s| s.len() == 32) {
        Some(secret) => secret,
        None => {
            let secret: [u8; 32] = rand::random();
            db.set_setting(SETTING_SECRET, &Value::from(hex::encode(secret)))?;
            secret.to_vec()
        }
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);
    Ok(hex::encode(hmac::sign(&key, purpose.as_bytes())))
}
