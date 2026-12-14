use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use db::DidactumDb;
use protocol::{ApiError, ErrorCode, KioskStatus};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const EVENT_KIOSK_STATUS: &str = "didactum:kiosk-status";
pub const EVENT_KIOSK_UNLOCK_REQUESTED: &str = "didactum:kiosk-unlock-requested";

pub const PBKDF2_ITERATIONS: u32 = 600_000;
const PBKDF2_SALT_LEN: usize = 16;
const PBKDF2_DK_LEN: usize = 32;
const PBKDF2_PREFIX: &str = "pbkdf2-sha256";
const MAX_ACCEPTED_ITERATIONS: u32 = 5_000_000;

/// Maximum persisted brute-force lockout window (5 minutes), also used to clamp clock skew.
pub const MAX_COOLDOWN_MS: i64 = 300_000;

pub const SETTING_PASSWORD_HASH: &str = "kiosk_password_hash";
pub const SETTING_RECOVERY_HASH: &str = "kiosk_recovery_hash";
pub const SETTING_AUTO_ENTER: &str = "kiosk_auto_enter";
pub const SETTING_FAILED_ATTEMPTS: &str = "kiosk_failed_attempts";
pub const SETTING_LOCKED_UNTIL_MS: &str = "kiosk_locked_until_ms";

/// Unambiguous 32-character uppercase alphabet (excludes 0, O, 1, I).
/// Length is an exact power of two (32 = 2^5) so indexing `byte & 0x1F` has zero modulo bias.
const RECOVERY_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const RECOVERY_PREFIX: &str = "DIDACTUM";
const RECOVERY_GROUPS: usize = 3;
const RECOVERY_GROUP_LEN: usize = 4;

const MIN_PASSWORD_CHARS: usize = 4;

/// macOS helpers that may take focus from a locked kiosk while AirDrop is allowed: the AirDrop
/// accept/decline prompt, its sharing UI and notification banners. Exact bundle ids only;
/// Finder, Photos, Preview, Safari and every other app always lose focus straight back.
pub const AIRDROP_UI_BUNDLE_IDS: &[&str] = &[
    "com.apple.Sharing.AirDropUI",
    "com.apple.UserNotificationCenter",
    "com.apple.notificationcenterui",
    "com.apple.SharingUIService",
    "com.apple.share.AirDrop.send",
    "com.apple.sharingd",
    "com.apple.sharing.ShareSheetUI",
    "com.apple.AirDrop",
    "com.apple.AirDropHelper",
];

/// Whether a locked kiosk lets the app `bundle_id` stay in front.
pub fn kiosk_may_yield_focus_to(bundle_id: Option<&str>, allow_airdrop: bool) -> bool {
    allow_airdrop && bundle_id.is_some_and(|id| AIRDROP_UI_BUNDLE_IDS.contains(&id))
}

/// Axis-aligned rectangle in macOS AppKit screen coordinates (`y` grows upward;
/// `y` is the bottom edge and `y + height` is the top edge).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ScreenRect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Bottom edge (`origin.y` in AppKit coordinates).
    pub const fn min_y(self) -> f64 {
        self.y
    }

    /// Top edge (`origin.y + size.height` in AppKit coordinates).
    pub fn max_y(self) -> f64 {
        self.y + self.height
    }
}

/// Minimum clamped kiosk window height in points, matching `macos_kiosk.m`.
pub const MIN_KIOSK_FRAME_HEIGHT: f64 = 200.0;

/// Computes the initial kiosk target frame for `screen`, subtracting the top notch band
/// (`safe_top`, i.e. `NSScreen.safeAreaInsets.top`) while keeping the bottom edge flush
/// with `screen.y`. Mirrors `didactum_kiosk_target_frame_for_screen` in `macos_kiosk.m`.
pub fn kiosk_target_frame(screen: ScreenRect, safe_top: f64) -> ScreenRect {
    let mut f = screen;
    if safe_top.is_finite() && safe_top > 0.0 && safe_top < f.height {
        f.height -= safe_top;
    }
    f
}

/// Mirrors `didactum_kiosk_fit_window` in `macos_kiosk.m`: computes the target frame for
/// `screen` (respecting `safe_top`), then applies the bottom-edge recovery clamp if AppKit's
/// `constrainFrameRect:toScreen:` pushed the titled window downward by `appkit_downward_shift`
/// points (e.g., against a menu bar that has not finished hiding yet).
///
/// Guarantees the returned frame's bottom edge is never below `screen.y`.
pub fn fit_kiosk_frame(screen: ScreenRect, safe_top: f64, appkit_downward_shift: f64) -> ScreenRect {
    let target = kiosk_target_frame(screen, safe_top);
    let shift = if appkit_downward_shift.is_finite() && appkit_downward_shift > 0.0 {
        appkit_downward_shift
    } else {
        0.0
    };
    let actual = ScreenRect {
        x: target.x,
        y: target.y - shift,
        width: target.width,
        height: target.height,
    };
    if actual.y < screen.y {
        let cut = screen.y - actual.y;
        ScreenRect {
            x: screen.x,
            y: screen.y,
            width: actual.width,
            height: (actual.height - cut).max(MIN_KIOSK_FRAME_HEIGHT),
        }
    } else {
        actual
    }
}

pub type PlatformKioskHook = Arc<dyn Fn(bool) -> Result<(), String> + Send + Sync>;
pub type AirDropPolicyHook = Arc<dyn Fn(bool) + Send + Sync>;
pub type StatusObserver = Arc<dyn Fn(KioskStatus) + Send + Sync>;
pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetPasswordResult {
    pub status: KioskStatus,
    pub recovery_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EnableKioskResult {
    pub status: KioskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_code: Option<String>,
}

/// Self-contained HMAC-SHA256 (RFC 2104) built directly on `sha2::Sha256`.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let (mut inner, mut outer) = hmac_sha256_keyed_states(key);
    inner.update(data);
    let inner_digest = inner.finalize();
    outer.update(inner_digest);
    let out = outer.finalize();
    let mut result = [0u8; 32];
    result.copy_from_slice(&out);
    result
}

/// Precomputes the inner (`ipad`) and outer (`opad`) SHA-256 states for an HMAC key so
/// multi-round PBKDF2 does not re-hash the padded key block on every iteration.
fn hmac_sha256_keyed_states(key: &[u8]) -> (Sha256, Sha256) {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    let mut outer = Sha256::new();
    outer.update(opad);
    (inner, outer)
}

#[inline]
fn hmac_sha256_with_states(inner_base: &Sha256, outer_base: &Sha256, data: &[u8]) -> [u8; 32] {
    let mut inner = inner_base.clone();
    inner.update(data);
    let inner_digest = inner.finalize();
    let mut outer = outer_base.clone();
    outer.update(inner_digest);
    let out = outer.finalize();
    let mut result = [0u8; 32];
    result.copy_from_slice(&out);
    result
}

/// Self-contained RFC 2898 PBKDF2-HMAC-SHA256.
pub fn pbkdf2_hmac_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    dk_len: usize,
) -> Vec<u8> {
    assert!(iterations > 0, "PBKDF2 iterations must be > 0");
    if dk_len == 0 {
        return Vec::new();
    }

    let (inner_base, outer_base) = hmac_sha256_keyed_states(password);
    let blocks = dk_len.div_ceil(32);
    let mut derived = Vec::with_capacity(blocks * 32);

    let mut salt_and_index = Vec::with_capacity(salt.len() + 4);
    salt_and_index.extend_from_slice(salt);
    salt_and_index.extend_from_slice(&0u32.to_be_bytes());
    let index_offset = salt.len();

    for block_idx in 1..=(blocks as u32) {
        salt_and_index[index_offset..].copy_from_slice(&block_idx.to_be_bytes());
        let mut u = hmac_sha256_with_states(&inner_base, &outer_base, &salt_and_index);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha256_with_states(&inner_base, &outer_base, &u);
            let mut idx = 0;
            while idx < 32 {
                t[idx] ^= u[idx];
                idx += 1;
            }
        }
        derived.extend_from_slice(&t);
    }

    derived.truncate(dk_len);
    derived
}

/// Constant-time byte slice equality using a full-length XOR accumulator (no early return).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff: u8 = u8::from(a.len() != b.len());
    let len = a.len().max(b.len());
    for i in 0..len {
        let lhs = a.get(i).copied().unwrap_or(0);
        let rhs = b.get(i).copied().unwrap_or(0);
        diff |= lhs ^ rhs;
    }
    std::hint::black_box(diff) == 0
}

/// Hashes a secret using RFC 2898 PBKDF2-HMAC-SHA256 with 600,000 iterations and a 16-byte OS CSPRNG salt.
pub fn hash_secret(secret: &str) -> String {
    hash_secret_with_iterations(secret, PBKDF2_ITERATIONS)
}

fn hash_secret_with_iterations(secret: &str, iterations: u32) -> String {
    let mut salt = [0u8; PBKDF2_SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let dk = pbkdf2_hmac_sha256(secret.as_bytes(), &salt, iterations, PBKDF2_DK_LEN);
    format!(
        "{PBKDF2_PREFIX}${iterations}${}${}",
        hex::encode(salt),
        hex::encode(dk)
    )
}

/// Verifies `secret` against a stored `"pbkdf2-sha256$<iters>$<salt_hex>$<dk_hex>"` string in constant time.
pub fn verify_secret_hash(secret: &str, encoded_hash: &str) -> bool {
    let mut parts = encoded_hash.split('$');
    let Some(algo) = parts.next() else {
        return false;
    };
    let Some(iter_str) = parts.next() else {
        return false;
    };
    let Some(salt_hex) = parts.next() else {
        return false;
    };
    let Some(dk_hex) = parts.next() else {
        return false;
    };
    if parts.next().is_some() || algo != PBKDF2_PREFIX {
        return false;
    }

    let Ok(iterations) = iter_str.parse::<u32>() else {
        return false;
    };
    if iterations == 0 || iterations > MAX_ACCEPTED_ITERATIONS {
        return false;
    }

    let Ok(salt) = hex::decode(salt_hex) else {
        return false;
    };
    let Ok(expected_dk) = hex::decode(dk_hex) else {
        return false;
    };
    if salt.len() != PBKDF2_SALT_LEN || expected_dk.len() != PBKDF2_DK_LEN {
        return false;
    }

    let computed_dk = pbkdf2_hmac_sha256(secret.as_bytes(), &salt, iterations, PBKDF2_DK_LEN);
    constant_time_eq(&computed_dk, &expected_dk)
}

/// Generates a 1-time Educator Recovery Code (`DIDACTUM-XXXX-XXXX-XXXX`) using CSPRNG bytes
/// and an unambiguous uppercase/Crockford charset without `0`, `O`, `1`, or `I`.
pub fn generate_recovery_code() -> String {
    let mut raw = [0u8; RECOVERY_GROUPS * RECOVERY_GROUP_LEN];
    OsRng.fill_bytes(&mut raw);

    let mut out = String::with_capacity(
        RECOVERY_PREFIX.len() + RECOVERY_GROUPS * (1 + RECOVERY_GROUP_LEN),
    );
    out.push_str(RECOVERY_PREFIX);
    for group in 0..RECOVERY_GROUPS {
        out.push('-');
        for offset in 0..RECOVERY_GROUP_LEN {
            let idx = (raw[group * RECOVERY_GROUP_LEN + offset] & 0x1F) as usize;
            out.push(RECOVERY_ALPHABET[idx] as char);
        }
    }
    out
}

/// Normalizes a candidate recovery code by removing whitespace/hyphens and uppercasing ASCII.
/// Also accepts the 12-char body with or without the leading `DIDACTUM` prefix.
pub fn normalize_recovery_code(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() == RECOVERY_GROUPS * RECOVERY_GROUP_LEN && !cleaned.starts_with(RECOVERY_PREFIX)
    {
        format!("{RECOVERY_PREFIX}{cleaned}")
    } else {
        cleaned
    }
}

/// Returns `true` if `normalized` has the exact structural form of a normalized recovery code.
/// Depends only on the caller's own input, never on stored secrets.
fn looks_like_normalized_recovery_code(normalized: &str) -> bool {
    let expected_len = RECOVERY_PREFIX.len() + RECOVERY_GROUPS * RECOVERY_GROUP_LEN;
    if normalized.len() != expected_len || !normalized.starts_with(RECOVERY_PREFIX) {
        return false;
    }
    normalized.as_bytes()[RECOVERY_PREFIX.len()..]
        .iter()
        .all(|b| RECOVERY_ALPHABET.contains(b))
}

fn backoff_duration_ms(failed_attempts: u32) -> Option<i64> {
    match failed_attempts {
        0..=4 => None,
        5..=9 => Some(15_000),
        10..=14 => Some(60_000),
        _ => Some(MAX_COOLDOWN_MS),
    }
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecretMatch {
    Password,
    RecoveryCode,
}

struct KioskInner {
    active: AtomicBool,
    allow_airdrop: AtomicBool,
    airdrop_policy_hook: Mutex<Option<AirDropPolicyHook>>,
    supported: bool,
    pbkdf2_iterations: u32,
    auth_lock: Mutex<()>,
    platform_hook: Mutex<Option<PlatformKioskHook>>,
    status_observer: Mutex<Option<StatusObserver>>,
    clock: ClockFn,
}

/// Password-protected macOS Kiosk Mode manager.
///
/// Safe to share across Tauri desktop commands, `didactum_headless`, and tests.
/// Never persists `kiosk_active` to SQLite so an unexpected crash/reboot cannot
/// permanently trap a MacBook unless `kiosk_auto_enter` was explicitly enabled.
#[derive(Clone)]
pub struct KioskManager {
    inner: Arc<KioskInner>,
}

impl std::fmt::Debug for KioskManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KioskManager")
            .field("active", &self.is_active())
            .field("supported", &self.inner.supported)
            .finish_non_exhaustive()
    }
}

impl Default for KioskManager {
    fn default() -> Self {
        Self::new()
    }
}

impl KioskManager {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(system_now_ms))
    }

    pub fn with_clock(clock: ClockFn) -> Self {
        Self::with_clock_and_iterations(clock, PBKDF2_ITERATIONS)
    }

    /// Creates a `KioskManager` with an injectable clock and iteration count (intended for fast
    /// deterministic multi-attempt lockout tests; production code must use [`Self::new`]).
    pub fn with_clock_and_iterations(clock: ClockFn, iterations: u32) -> Self {
        assert!(iterations > 0, "PBKDF2 iterations must be > 0");
        Self {
            inner: Arc::new(KioskInner {
                active: AtomicBool::new(false),
                allow_airdrop: AtomicBool::new(true),
                airdrop_policy_hook: Mutex::new(None),
                supported: cfg!(target_os = "macos"),
                pbkdf2_iterations: iterations,
                auth_lock: Mutex::new(()),
                platform_hook: Mutex::new(None),
                status_observer: Mutex::new(None),
                clock,
            }),
        }
    }

    /// Registers the platform lock/unlock hook (wired to the native macOS AppKit shim in `lib.rs`;
    /// left unset/no-op in `didactum_headless` and unit tests).
    pub fn set_platform_hook(&self, hook: PlatformKioskHook) {
        let mut guard = self
            .inner
            .platform_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some(hook);
    }

    /// Registers an optional observer notified whenever kiosk status changes.
    pub fn set_status_observer(&self, observer: StatusObserver) {
        let mut guard = self
            .inner
            .status_observer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some(observer);
    }

    /// Classroom (`true`): AirDrop prompts may surface over the lock and Didactum may be shared.
    /// Exam (`false`): nothing but Didactum, ever.
    pub fn set_allow_airdrop(&self, allow: bool) {
        self.inner.allow_airdrop.store(allow, Ordering::SeqCst);
        let hook = self
            .inner
            .airdrop_policy_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(allow);
        }
    }

    pub fn allow_airdrop(&self) -> bool {
        self.inner.allow_airdrop.load(Ordering::SeqCst)
    }

    /// Registers the native policy push (the macOS shim); it is called once with the current value.
    pub fn set_airdrop_policy_hook(&self, hook: AirDropPolicyHook) {
        hook(self.allow_airdrop());
        *self
            .inner
            .airdrop_policy_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    pub fn is_active(&self) -> bool {
        self.inner.active.load(Ordering::SeqCst)
    }

    pub fn status(&self, db: &DidactumDb) -> Result<KioskStatus, ApiError> {
        let _guard = self
            .inner
            .auth_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.read_status_locked(db)
    }

    pub fn set_password(
        &self,
        db: &DidactumDb,
        current_password: Option<&str>,
        new_password: &str,
    ) -> Result<SetPasswordResult, ApiError> {
        validate_new_password(new_password)?;

        let status = {
            let _guard = self
                .inner
                .auth_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);

            if read_optional_string(db, SETTING_PASSWORD_HASH)?.is_some() {
                let Some(current) = current_password.filter(|s| !s.is_empty()) else {
                    return Err(ApiError::new(
                        ErrorCode::Forbidden,
                        "Current kiosk password is required.",
                    ));
                };
                self.verify_credential_locked(db, current, true)?;
                reset_failures_locked(db)?;
            }

            let pw_hash = hash_secret_with_iterations(new_password, self.inner.pbkdf2_iterations);
            let recovery_code = generate_recovery_code();
            let recovery_hash = hash_secret_with_iterations(
                &normalize_recovery_code(&recovery_code),
                self.inner.pbkdf2_iterations,
            );

            db.set_setting(SETTING_PASSWORD_HASH, &Value::String(pw_hash))?;
            db.set_setting(SETTING_RECOVERY_HASH, &Value::String(recovery_hash))?;
            reset_failures_locked(db)?;

            let status = self.read_status_locked(db)?;
            (status, recovery_code)
        };

        self.notify_status(status.0.clone());
        Ok(SetPasswordResult {
            status: status.0,
            recovery_code: status.1,
        })
    }

    pub fn set_auto_enter(
        &self,
        db: &DidactumDb,
        password: &str,
        auto_enter: bool,
    ) -> Result<KioskStatus, ApiError> {
        let status = {
            let _guard = self
                .inner
                .auth_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);

            let has_password = read_optional_string(db, SETTING_PASSWORD_HASH)?.is_some();
            if has_password {
                if password.is_empty() {
                    return Err(ApiError::new(
                        ErrorCode::Forbidden,
                        "Kiosk password is required to change auto-enter.",
                    ));
                }
                self.verify_credential_locked(db, password, false)?;
                reset_failures_locked(db)?;
            } else if auto_enter {
                return Err(ApiError::bad_request(
                    "Set a kiosk password before enabling auto-enter.",
                ));
            }

            db.set_setting(SETTING_AUTO_ENTER, &Value::Bool(auto_enter))?;
            self.read_status_locked(db)?
        };

        self.notify_status(status.clone());
        Ok(status)
    }

    pub fn enable(
        &self,
        db: &DidactumDb,
        password: Option<&str>,
        auto_enter: Option<bool>,
    ) -> Result<EnableKioskResult, ApiError> {
        let mut prior_auto_enter = false;
        let generated_recovery = {
            let _guard = self
                .inner
                .auth_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);

            let has_password = read_optional_string(db, SETTING_PASSWORD_HASH)?.is_some();
            if !has_password {
                prior_auto_enter = read_bool(db, SETTING_AUTO_ENTER)?;
                let Some(pw) = password else {
                    return Err(ApiError::bad_request(
                        "A password of at least 4 characters is required to enable Kiosk Mode.",
                    ));
                };
                validate_new_password(pw)?;

                let pw_hash = hash_secret_with_iterations(pw, self.inner.pbkdf2_iterations);
                let recovery_code = generate_recovery_code();
                let recovery_hash = hash_secret_with_iterations(
                    &normalize_recovery_code(&recovery_code),
                    self.inner.pbkdf2_iterations,
                );

                db.set_setting(SETTING_PASSWORD_HASH, &Value::String(pw_hash))?;
                db.set_setting(SETTING_RECOVERY_HASH, &Value::String(recovery_hash))?;
                reset_failures_locked(db)?;
                if let Some(ae) = auto_enter {
                    db.set_setting(SETTING_AUTO_ENTER, &Value::Bool(ae))?;
                }
                Some(recovery_code)
            } else {
                let current_auto_enter = read_bool(db, SETTING_AUTO_ENTER)?;
                let changing_auto_enter = auto_enter.is_some_and(|ae| ae != current_auto_enter);

                if changing_auto_enter {
                    let Some(pw) = password.filter(|s| !s.is_empty()) else {
                        return Err(ApiError::new(
                            ErrorCode::Forbidden,
                            "Kiosk password is required to change auto-enter.",
                        ));
                    };
                    self.verify_credential_locked(db, pw, false)?;
                    reset_failures_locked(db)?;
                    if let Some(ae) = auto_enter {
                        db.set_setting(SETTING_AUTO_ENTER, &Value::Bool(ae))?;
                    }
                } else if let Some(pw) = password.filter(|s| !s.is_empty()) {
                    self.verify_credential_locked(db, pw, false)?;
                    reset_failures_locked(db)?;
                }
                None
            }
        };

        // Invoke platform OS lock hook outside `auth_lock` to avoid re-entrant deadlocks.
        if let Err(err) = self.apply_platform_hook(true) {
            if generated_recovery.is_some() {
                // The caller never saw the recovery code: do not strand a password they cannot unlock.
                let _guard = self
                    .inner
                    .auth_lock
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for key in [SETTING_PASSWORD_HASH, SETTING_RECOVERY_HASH] {
                    if let Err(e) = db.set_setting(key, &Value::Null) {
                        tracing::warn!(error = %e, "could not roll back kiosk credentials");
                    }
                }
                if let Err(e) = db.set_setting(SETTING_AUTO_ENTER, &Value::Bool(prior_auto_enter)) {
                    tracing::warn!(error = %e, "could not roll back kiosk auto-enter");
                }
            }
            return Err(err);
        }
        self.inner.active.store(true, Ordering::SeqCst);

        let status = self.status(db)?;
        self.notify_status(status.clone());
        Ok(EnableKioskResult {
            status,
            recovery_code: generated_recovery,
        })
    }

    pub fn disable(&self, db: &DidactumDb, secret: &str) -> Result<KioskStatus, ApiError> {
        self.disable_detailed(db, secret).map(|(status, _)| status)
    }

    /// [`Self::disable`], also reporting whether the one-time recovery code was what unlocked.
    pub fn disable_detailed(
        &self,
        db: &DidactumDb,
        secret: &str,
    ) -> Result<(KioskStatus, bool), ApiError> {
        let matched = {
            let _guard = self
                .inner
                .auth_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);

            if read_optional_string(db, SETTING_PASSWORD_HASH)?.is_none() {
                None
            } else {
                Some(self.verify_credential_locked(db, secret, true)?)
            }
        };

        // Release platform OS lock before consuming 1-time recovery code.
        self.apply_platform_hook(false)?;
        self.inner.active.store(false, Ordering::SeqCst);

        let used_recovery_code = matched == Some(SecretMatch::RecoveryCode);
        let status = {
            let _guard = self
                .inner
                .auth_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);

            if let Some(kind) = matched {
                reset_failures_locked(db)?;
                if kind == SecretMatch::RecoveryCode {
                    db.set_setting(SETTING_RECOVERY_HASH, &Value::Null)?;
                    db.set_setting(SETTING_AUTO_ENTER, &Value::Bool(false))?;
                }
            }
            self.read_status_locked(db)?
        };

        self.notify_status(status.clone());
        Ok((status, used_recovery_code))
    }

    fn apply_platform_hook(&self, lock: bool) -> Result<(), ApiError> {
        let hook = {
            let guard = self
                .inner
                .platform_hook
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.clone()
        };
        if let Some(hook) = hook {
            hook(lock).map_err(|msg| {
                ApiError::internal(format!(
                    "failed to {} macOS kiosk lock: {msg}",
                    if lock { "enter" } else { "exit" }
                ))
            })?;
        }
        Ok(())
    }

    fn notify_status(&self, status: KioskStatus) {
        let observer = {
            let guard = self
                .inner
                .status_observer
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.clone()
        };
        if let Some(observer) = observer {
            observer(status);
        }
    }

    fn now_ms(&self) -> i64 {
        (self.inner.clock)()
    }

    fn read_clamped_locked_until_locked(
        &self,
        db: &DidactumDb,
        now_ms: i64,
    ) -> Result<Option<i64>, ApiError> {
        let Some(raw) = read_optional_i64(db, SETTING_LOCKED_UNTIL_MS)? else {
            return Ok(None);
        };
        let max_allowed = now_ms.saturating_add(MAX_COOLDOWN_MS);
        let clamped = if raw > max_allowed {
            db.set_setting(SETTING_LOCKED_UNTIL_MS, &Value::from(max_allowed))?;
            max_allowed
        } else {
            raw
        };
        if clamped > now_ms {
            Ok(Some(clamped))
        } else {
            Ok(None)
        }
    }

    fn read_status_locked(&self, db: &DidactumDb) -> Result<KioskStatus, ApiError> {
        let now_ms = self.now_ms();
        let has_password = read_optional_string(db, SETTING_PASSWORD_HASH)?.is_some();
        let auto_enter = has_password && read_bool(db, SETTING_AUTO_ENTER)?;
        let failed_attempts = read_u32(db, SETTING_FAILED_ATTEMPTS)?;
        let locked_until_ms = self.read_clamped_locked_until_locked(db, now_ms)?;
        Ok(KioskStatus {
            active: self.is_active(),
            has_password,
            auto_enter,
            locked_until_ms,
            failed_attempts,
            supported: self.inner.supported,
        })
    }

    fn verify_credential_locked(
        &self,
        db: &DidactumDb,
        secret: &str,
        allow_recovery_code: bool,
    ) -> Result<SecretMatch, ApiError> {
        let now_ms = self.now_ms();
        if let Some(locked_until) = self.read_clamped_locked_until_locked(db, now_ms)? {
            let remaining_ms = locked_until.saturating_sub(now_ms);
            let remaining_secs = remaining_ms.saturating_add(999) / 1000;
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                format!("Too many failed attempts. Try again in {remaining_secs}s."),
            ));
        }

        let pw_hash = read_optional_string(db, SETTING_PASSWORD_HASH)?;
        let recovery_hash = if allow_recovery_code {
            read_optional_string(db, SETTING_RECOVERY_HASH)?
        } else {
            None
        };

        let matched_password = pw_hash
            .as_deref()
            .is_some_and(|h| verify_secret_hash(secret, h));

        let matched_recovery = if let Some(ref rec_hash) = recovery_hash {
            let normalized = normalize_recovery_code(secret);
            looks_like_normalized_recovery_code(&normalized)
                && verify_secret_hash(&normalized, rec_hash)
        } else {
            false
        };

        if matched_password {
            return Ok(SecretMatch::Password);
        }
        if matched_recovery {
            return Ok(SecretMatch::RecoveryCode);
        }

        let failed = read_u32(db, SETTING_FAILED_ATTEMPTS)?.saturating_add(1);
        db.set_setting(SETTING_FAILED_ATTEMPTS, &Value::from(failed))?;
        if let Some(cooldown_ms) = backoff_duration_ms(failed) {
            let locked_until = now_ms.saturating_add(cooldown_ms);
            db.set_setting(SETTING_LOCKED_UNTIL_MS, &Value::from(locked_until))?;
            let secs = cooldown_ms / 1000;
            return Err(ApiError::new(
                ErrorCode::Forbidden,
                format!("Invalid kiosk password. Too many failed attempts; locked for {secs}s."),
            ));
        }

        Err(ApiError::new(
            ErrorCode::Forbidden,
            "Invalid kiosk password.",
        ))
    }
}

fn validate_new_password(password: &str) -> Result<(), ApiError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(ApiError::bad_request(format!(
            "Kiosk password must be at least {MIN_PASSWORD_CHARS} characters."
        )));
    }
    Ok(())
}

fn reset_failures_locked(db: &DidactumDb) -> Result<(), ApiError> {
    db.set_setting(SETTING_FAILED_ATTEMPTS, &Value::from(0u32))?;
    db.set_setting(SETTING_LOCKED_UNTIL_MS, &Value::Null)?;
    Ok(())
}

fn read_optional_string(db: &DidactumDb, key: &str) -> Result<Option<String>, ApiError> {
    Ok(db
        .get_setting(key)?
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.is_empty()))
}

fn read_bool(db: &DidactumDb, key: &str) -> Result<bool, ApiError> {
    Ok(db
        .get_setting(key)?
        .and_then(|v| v.as_bool())
        .unwrap_or(false))
}

fn read_u32(db: &DidactumDb, key: &str) -> Result<u32, ApiError> {
    Ok(db
        .get_setting(key)?
        .and_then(|v| v.as_u64())
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(0))
}

fn read_optional_i64(db: &DidactumDb, key: &str) -> Result<Option<i64>, ApiError> {
    Ok(db.get_setting(key)?.and_then(|v| v.as_i64()))
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod native {
    use std::ffi::{c_char, c_void, CString};

    use super::AIRDROP_UI_BUNDLE_IDS;

    extern "C" {
        fn didactum_kiosk_set_airdrop_policy(allow: i32, ids: *const *const c_char, count: usize);
        fn didactum_kiosk_window_level_for_airdrop(allow_airdrop: i32) -> i32;
        fn didactum_share_file_via_airdrop(path_utf8: *const c_char) -> i32;
        fn didactum_kiosk_enter(ns_window_ptr: *mut c_void) -> i32;
        fn didactum_kiosk_exit(ns_window_ptr: *mut c_void) -> i32;
        fn didactum_kiosk_is_locked() -> i32;
        fn didactum_kiosk_is_main_thread() -> i32;
        fn didactum_kiosk_install_terminate_guard();
        fn didactum_kiosk_set_unlock_callback(cb: Option<extern "C" fn()>);
        fn didactum_kiosk_allow_updater_exit(allow: i32);
        fn didactum_system_idle_seconds() -> f64;
        fn didactum_set_sleep_callback(cb: Option<extern "C" fn()>);
    }

    /// Lets the next terminate through the Kiosk guard. Only the updater's own relaunch
    /// calls this; a learner's Cmd+Q stays blocked.
    pub fn allow_updater_exit(allow: bool) {
        // SAFETY: Atomically stores a flag read by `applicationShouldTerminate:`.
        unsafe { didactum_kiosk_allow_updater_exit(i32::from(allow)) };
    }

    /// Time since the last keyboard, mouse or trackpad event in this login session.
    pub fn system_idle() -> Option<std::time::Duration> {
        // SAFETY: A pure CoreGraphics query, safe from any thread.
        let secs = unsafe { didactum_system_idle_seconds() };
        secs.is_finite().then(|| std::time::Duration::from_secs_f64(secs.max(0.0)))
    }

    /// `cb` runs on the main thread when macOS is about to sleep (`None` removes it).
    pub fn set_sleep_callback(cb: Option<extern "C" fn()>) {
        // SAFETY: The shim stores the pointer atomically and registers its observer on the
        // main thread.
        unsafe { didactum_set_sleep_callback(cb) };
    }

    /// Pushes the AirDrop allowlist (owned by [`AIRDROP_UI_BUNDLE_IDS`]) and the flag to AppKit.
    pub fn set_airdrop_policy(allow: bool) {
        let owned: Vec<CString> = AIRDROP_UI_BUNDLE_IDS
            .iter()
            .filter_map(|id| CString::new(*id).ok())
            .collect();
        let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        // SAFETY: `ptrs` holds `ptrs.len()` NUL-terminated strings that outlive the call; the
        // shim copies them into an NSSet before returning.
        unsafe { didactum_kiosk_set_airdrop_policy(i32::from(allow), ptrs.as_ptr(), ptrs.len()) };
    }

    /// Opens the AirDrop sharing service (never the full share picker) for `path`.
    pub fn share_file_via_airdrop(path: &std::path::Path) -> Result<(), String> {
        let c_path = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "path contains a NUL byte".to_string())?;
        // SAFETY: `c_path` is a valid NUL-terminated string for the duration of the call; the
        // shim runs the AppKit work on the main thread and copies the path.
        match unsafe { didactum_share_file_via_airdrop(c_path.as_ptr()) } {
            0 => Ok(()),
            -2 => Err("AirDrop is not available. Turn on Wi-Fi and Bluetooth, then try again.".into()),
            -3 => Err("AirDrop is turned off for this Kiosk session.".into()),
            -4 => Err("An AirDrop share is already open.".into()),
            rc => Err(format!("AirDrop could not start (code {rc}).")),
        }
    }

    /// Returns the native `NSWindowLevel` used by Kiosk Mode (`21` in Classroom AirDrop mode so
    /// macOS Notification Center's layer-23 banner stays visible; `23` in Exam mode).
    pub fn window_level_for_airdrop(allow: bool) -> i32 {
        // SAFETY: Pure CoreGraphics level lookup with no global state mutation.
        unsafe { didactum_kiosk_window_level_for_airdrop(i32::from(allow)) }
    }

    pub fn is_locked() -> bool {
        // SAFETY: Reads an atomic integer in `macos_kiosk.m`; safe from any thread.
        unsafe { didactum_kiosk_is_locked() != 0 }
    }

    pub fn is_main_thread() -> bool {
        // SAFETY: Calls `[NSThread isMainThread]` in `macos_kiosk.m`; thread-safe.
        unsafe { didactum_kiosk_is_main_thread() != 0 }
    }

    pub fn install_terminate_guard() {
        // SAFETY: Dispatches safely to the main thread in `macos_kiosk.m` and is idempotent.
        unsafe { didactum_kiosk_install_terminate_guard() };
    }

    pub fn set_unlock_callback(cb: Option<extern "C" fn()>) {
        // SAFETY: Atomically stores a C function pointer read by `applicationShouldTerminate:`.
        unsafe { didactum_kiosk_set_unlock_callback(cb) };
    }

    /// Enters native macOS Kiosk Mode for the given `NSWindow *` pointer.
    ///
    /// # Safety
    /// `ns_window_ptr` must be either null (returns `Err`) or a valid live `NSWindow *` pointer.
    pub unsafe fn enter(ns_window_ptr: *mut c_void) -> Result<(), String> {
        let rc = didactum_kiosk_enter(ns_window_ptr);
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("didactum_kiosk_enter returned {rc}"))
        }
    }

    /// Exits native macOS Kiosk Mode and restores the window's saved state.
    ///
    /// # Safety
    /// `ns_window_ptr` must be either null (uses saved weak main window) or a valid `NSWindow *`.
    pub unsafe fn exit(ns_window_ptr: *mut c_void) -> Result<(), String> {
        let rc = didactum_kiosk_exit(ns_window_ptr);
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("didactum_kiosk_exit returned {rc}"))
        }
    }
}
