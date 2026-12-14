use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use db::DidactumDb;
use didactum_desktop_lib::kiosk::{
    constant_time_eq, generate_recovery_code, normalize_recovery_code, pbkdf2_hmac_sha256,
    verify_secret_hash, KioskManager, MAX_COOLDOWN_MS, PBKDF2_ITERATIONS, SETTING_LOCKED_UNTIL_MS,
    SETTING_PASSWORD_HASH, SETTING_RECOVERY_HASH,
};
use protocol::ErrorCode;
use serde_json::Value;

const FAST_TEST_ITERATIONS: u32 = 1_000;

fn test_clock(initial_ms: i64) -> (Arc<AtomicI64>, Arc<dyn Fn() -> i64 + Send + Sync>) {
    let now = Arc::new(AtomicI64::new(initial_ms));
    let now_clone = Arc::clone(&now);
    let clock = Arc::new(move || now_clone.load(Ordering::SeqCst));
    (now, clock)
}

fn fast_kiosk(initial_ms: i64) -> (Arc<AtomicI64>, KioskManager) {
    let (now, clock) = test_clock(initial_ms);
    (now, KioskManager::with_clock_and_iterations(clock, FAST_TEST_ITERATIONS))
}

#[test]
fn pbkdf2_hmac_sha256_matches_rfc_6070_vectors() {
    struct Pbkdf2Vector {
        password: &'static [u8],
        salt: &'static [u8],
        iterations: u32,
        dk_len: usize,
        expected_hex: &'static str,
    }

    // Standard PBKDF2-HMAC-SHA256 vectors (RFC 6070 inputs / draft-josefsson-pbkdf2-test-vectors).
    let cases = [
        Pbkdf2Vector {
            password: b"password",
            salt: b"salt",
            iterations: 1,
            dk_len: 32,
            expected_hex: "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b",
        },
        Pbkdf2Vector {
            password: b"password",
            salt: b"salt",
            iterations: 2,
            dk_len: 32,
            expected_hex: "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43",
        },
        Pbkdf2Vector {
            password: b"password",
            salt: b"salt",
            iterations: 4096,
            dk_len: 32,
            expected_hex: "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a",
        },
        Pbkdf2Vector {
            password: b"passwordPASSWORDpassword",
            salt: b"saltSALTsaltSALTsaltSALTsaltSALTsalt",
            iterations: 4096,
            dk_len: 40,
            expected_hex:
                "348c89dbcbd32b2f32d814b8116e84cf2b17347ebc1800181c4e2a1fb8dd53e1c635518c7dac47e9",
        },
        Pbkdf2Vector {
            password: b"pass\0word",
            salt: b"sa\0lt",
            iterations: 4096,
            dk_len: 16,
            expected_hex: "89b69d0516f829893c696226650a8687",
        },
    ];

    for v in cases {
        let dk = pbkdf2_hmac_sha256(v.password, v.salt, v.iterations, v.dk_len);
        assert_eq!(
            hex::encode(&dk),
            v.expected_hex,
            "PBKDF2 vector mismatch for iterations={}, dk_len={}",
            v.iterations,
            v.dk_len
        );
    }

    assert!(constant_time_eq(b"didactum-secret", b"didactum-secret"));
    assert!(!constant_time_eq(b"didactum-secret", b"didactum-secreT"));
    assert!(!constant_time_eq(b"short", b"longer-value"));
}

#[test]
fn production_default_uses_600000_pbkdf2_iterations_and_verifies() {
    let db = DidactumDb::open_in_memory().expect("open in-memory db");
    let kiosk = KioskManager::new();

    let enabled = kiosk
        .enable(&db, Some("prod-secret-600k"), Some(false))
        .expect("enable with default 600k iterations");
    assert!(enabled.status.active);
    assert!(enabled.status.has_password);

    let stored_hash = db
        .get_setting(SETTING_PASSWORD_HASH)
        .unwrap()
        .and_then(|v| v.as_str().map(str::to_string))
        .expect("password hash persisted");
    assert_eq!(PBKDF2_ITERATIONS, 600_000, "production PBKDF2 work factor must be 600,000");
    assert!(
        stored_hash.starts_with("pbkdf2-sha256$600000$"),
        "expected literal 600000 iterations in stored hash, got: {stored_hash}"
    );
    assert!(!stored_hash.contains("prod-secret-600k"));

    // Fast near-miss derived-key checks (1000 iterations) so flipping a single byte in the middle
    // or tail of dk (leaving byte 0 identical) or truncating dk fails verification.
    let fast_db = DidactumDb::open_in_memory().expect("open in-memory db");
    let (_now, fast) = fast_kiosk(1_700_000_000_000);
    fast.enable(&fast_db, Some("near-miss-pass"), Some(false)).unwrap();
    let fast_hash = fast_db
        .get_setting(SETTING_PASSWORD_HASH)
        .unwrap()
        .and_then(|v| v.as_str().map(str::to_string))
        .expect("fast password hash persisted");
    assert!(verify_secret_hash("near-miss-pass", &fast_hash));

    let parts: Vec<&str> = fast_hash.split('$').collect();
    assert_eq!(parts.len(), 4);
    let dk = hex::decode(parts[3]).expect("valid hex dk");
    assert_eq!(dk.len(), 32);

    let mut tail_flipped = dk.clone();
    tail_flipped[31] ^= 0x01;
    let tail_hash = format!("{}${}${}${}", parts[0], parts[1], parts[2], hex::encode(&tail_flipped));
    assert!(
        !verify_secret_hash("near-miss-pass", &tail_hash),
        "single-bit flip in the last byte of dk must fail verification"
    );

    let mut mid_flipped = dk.clone();
    mid_flipped[16] ^= 0x80;
    let mid_hash = format!("{}${}${}${}", parts[0], parts[1], parts[2], hex::encode(&mid_flipped));
    assert!(
        !verify_secret_hash("near-miss-pass", &mid_hash),
        "single-bit flip in the middle of dk must fail verification"
    );

    let truncated_hash = format!("{}${}${}${}", parts[0], parts[1], parts[2], hex::encode(&dk[..31]));
    assert!(
        !verify_secret_hash("near-miss-pass", &truncated_hash),
        "truncated dk must fail verification"
    );

    let wrong = kiosk
        .disable(&db, "prod-secret-600K")
        .expect_err("wrong case must be rejected");
    assert_eq!(wrong.code, ErrorCode::Forbidden);
    assert!(kiosk.is_active());

    let unlocked = kiosk
        .disable(&db, "prod-secret-600k")
        .expect("correct password unlocks");
    assert!(!unlocked.active);
    assert_eq!(unlocked.failed_attempts, 0);
}

#[test]
fn password_set_verify_rotate_and_platform_hook() {
    let db = DidactumDb::open_in_memory().expect("open in-memory db");
    let (_now, kiosk) = fast_kiosk(1_700_000_000_000);

    let hook_events: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
    let hook_events_ref = Arc::clone(&hook_events);
    kiosk.set_platform_hook(Arc::new(move |lock| {
        hook_events_ref.lock().unwrap().push(lock);
        Ok(())
    }));

    // Short password must be rejected.
    let err = kiosk
        .set_password(&db, None, "123")
        .expect_err("short password must fail");
    assert_eq!(err.code, ErrorCode::BadRequest);

    // Setting initial password stores ONLY PBKDF2-SHA256 hash.
    let initial = kiosk
        .set_password(&db, None, "teacher-pass-1")
        .expect("set initial password");
    assert!(initial.status.has_password);
    assert!(!initial.status.active);
    assert!(initial.recovery_code.starts_with("DIDACTUM-"));
    assert_eq!(initial.recovery_code.split('-').count(), 4);

    let stored_hash = db
        .get_setting(SETTING_PASSWORD_HASH)
        .unwrap()
        .and_then(|v| v.as_str().map(str::to_string))
        .expect("password hash persisted");
    assert!(!stored_hash.contains("teacher-pass-1"));
    assert!(verify_secret_hash("teacher-pass-1", &stored_hash));
    assert!(!verify_secret_hash("teacher-pass-2", &stored_hash));

    // Rotate password: wrong current password must fail, valid current password succeeds.
    let rotate_err = kiosk
        .set_password(&db, Some("wrong-pass"), "teacher-pass-2")
        .expect_err("wrong current password must fail");
    assert_eq!(rotate_err.code, ErrorCode::Forbidden);

    let rotated = kiosk
        .set_password(&db, Some("teacher-pass-1"), "teacher-pass-2")
        .expect("rotate password");
    assert_ne!(rotated.recovery_code, initial.recovery_code);
    assert_eq!(rotated.status.failed_attempts, 0);

    // Changing auto_enter without password via enable() must be rejected.
    let ae_err = kiosk
        .enable(&db, None, Some(true))
        .expect_err("changing auto_enter without password must fail");
    assert_eq!(ae_err.code, ErrorCode::Forbidden);
    assert!(!kiosk.is_active());

    // set_auto_enter requires valid password when password is set.
    let set_ae_err = kiosk
        .set_auto_enter(&db, "wrong-pass", true)
        .expect_err("wrong password must not change auto_enter");
    assert_eq!(set_ae_err.code, ErrorCode::Forbidden);
    let set_ae_ok = kiosk
        .set_auto_enter(&db, "teacher-pass-2", true)
        .expect("valid password sets auto_enter");
    assert!(set_ae_ok.auto_enter);

    // Immediate "Lock Now" without re-entering password succeeds when already configured.
    let enabled = kiosk
        .enable(&db, None, None)
        .expect("lock now without password");
    assert!(enabled.status.active);
    assert!(enabled.recovery_code.is_none());
    assert!(kiosk.is_active());

    // Fresh KioskManager on same DB must NOT inherit active=true across crash/reboot.
    let after_crash = KioskManager::new();
    assert!(!after_crash.is_active());
    assert!(!after_crash.status(&db).unwrap().active);

    // Wrong password cannot unlock; correct rotated password unlocks.
    let wrong = kiosk
        .disable(&db, "teacher-pass-1")
        .expect_err("old password must be rejected");
    assert_eq!(wrong.code, ErrorCode::Forbidden);
    assert!(kiosk.is_active());

    let unlocked = kiosk
        .disable(&db, "teacher-pass-2")
        .expect("correct password unlocks");
    assert!(!unlocked.active);
    assert_eq!(unlocked.failed_attempts, 0);
    assert!(!kiosk.is_active());
    assert_eq!(*hook_events.lock().unwrap(), vec![true, false]);
}

#[test]
fn persistent_bruteforce_lockout_and_clock_skew_clamp() {
    let db = DidactumDb::open_in_memory().expect("open in-memory db");
    let (now, clock) = test_clock(1_700_000_000_000);
    let kiosk = KioskManager::with_clock_and_iterations(Arc::clone(&clock), FAST_TEST_ITERATIONS);

    let enabled = kiosk
        .enable(&db, Some("class-2026"), Some(false))
        .expect("initial enable sets password");
    assert!(enabled.status.active);
    assert!(enabled.recovery_code.is_some());

    // 4 wrong attempts: allowed without cooldown yet.
    for attempt in 1..=4 {
        let err = kiosk
            .disable(&db, "nope")
            .expect_err("wrong password must fail");
        assert_eq!(err.code, ErrorCode::Forbidden);
        let st = kiosk.status(&db).unwrap();
        assert_eq!(st.failed_attempts, attempt);
        assert!(st.locked_until_ms.is_none());
    }

    // 5th wrong attempt triggers 15-second cooldown persisted in SQLite.
    let err5 = kiosk
        .disable(&db, "nope")
        .expect_err("5th wrong attempt triggers lockout");
    assert_eq!(err5.code, ErrorCode::Forbidden);
    let st5 = kiosk.status(&db).unwrap();
    assert_eq!(st5.failed_attempts, 5);
    assert_eq!(st5.locked_until_ms, Some(1_700_000_015_000));

    // A brand-new KioskManager (simulating reboot) MUST still enforce the persisted cooldown,
    // even if the correct password is supplied during the cooldown window!
    let rebooted =
        KioskManager::with_clock_and_iterations(Arc::clone(&clock), FAST_TEST_ITERATIONS);
    let locked_err = rebooted
        .disable(&db, "class-2026")
        .expect_err("persisted lockout must survive reboot");
    assert_eq!(locked_err.code, ErrorCode::Forbidden);
    assert!(
        locked_err.message.contains("15s"),
        "expected remaining seconds in error message, got: {}",
        locked_err.message
    );

    // Clock-skew attack / backward clock jump: a stored locked_until_ms 10 years in the future
    // must be clamped to <= now_ms + MAX_COOLDOWN_MS (300s).
    let far_future = now.load(Ordering::SeqCst) + 10 * 365 * 24 * 3600 * 1000;
    db.set_setting(SETTING_LOCKED_UNTIL_MS, &Value::from(far_future))
        .unwrap();
    let clamped = rebooted.status(&db).unwrap();
    assert_eq!(
        clamped.locked_until_ms,
        Some(now.load(Ordering::SeqCst) + MAX_COOLDOWN_MS)
    );

    // Advance clock past the clamped cooldown, then trigger escalating 60s and 300s lockouts.
    now.fetch_add(MAX_COOLDOWN_MS + 1_000, Ordering::SeqCst);
    for _ in 6..=9 {
        let _ = rebooted.disable(&db, "bad");
        now.fetch_add(16_000, Ordering::SeqCst);
    }
    let _ = rebooted.disable(&db, "bad"); // 10th failure -> 60s
    let st10 = rebooted.status(&db).unwrap();
    assert_eq!(st10.failed_attempts, 10);
    assert_eq!(st10.locked_until_ms, Some(now.load(Ordering::SeqCst) + 60_000));

    now.fetch_add(61_000, Ordering::SeqCst);
    for _ in 11..=14 {
        let _ = rebooted.disable(&db, "bad");
        now.fetch_add(61_000, Ordering::SeqCst);
    }
    let _ = rebooted.disable(&db, "bad"); // 15th failure -> 300s
    let st15 = rebooted.status(&db).unwrap();
    assert_eq!(st15.failed_attempts, 15);
    assert_eq!(
        st15.locked_until_ms,
        Some(now.load(Ordering::SeqCst) + MAX_COOLDOWN_MS)
    );

    // After cooldown expires, valid password succeeds and resets counters.
    now.fetch_add(MAX_COOLDOWN_MS + 1_000, Ordering::SeqCst);
    let ok = kiosk.disable(&db, "class-2026").expect("unlock after cooldown");
    assert!(!ok.active);
    assert_eq!(ok.failed_attempts, 0);
    assert!(ok.locked_until_ms.is_none());
}

#[test]
fn one_time_recovery_code_unlocks_clears_hash_and_disables_auto_enter() {
    let db = DidactumDb::open_in_memory().expect("open in-memory db");
    let (_now, kiosk) = fast_kiosk(1_700_000_000_000);

    // Verify recovery code charset never contains ambiguous characters (0, O, 1, I).
    for _ in 0..32 {
        let code = generate_recovery_code();
        assert!(code.starts_with("DIDACTUM-"));
        let body = &code["DIDACTUM-".len()..];
        assert_eq!(body.len(), 14); // XXXX-XXXX-XXXX
        for ch in body.chars().filter(|c| *c != '-') {
            assert!(
                !matches!(ch, '0' | 'O' | '1' | 'I'),
                "ambiguous char {ch} in recovery code {code}"
            );
        }
    }

    let enabled = kiosk
        .enable(&db, Some("study-pass"), Some(true))
        .expect("enable with auto_enter");
    assert!(enabled.status.active);
    assert!(enabled.status.auto_enter);
    let recovery_code = enabled.recovery_code.expect("recovery code returned once");

    // Unlock using lowercase, hyphenless variant of recovery code.
    let mangled = recovery_code.to_ascii_lowercase().replace('-', " ");
    assert_eq!(
        normalize_recovery_code(&mangled),
        normalize_recovery_code(&recovery_code)
    );
    let unlocked = kiosk
        .disable(&db, &mangled)
        .expect("normalized recovery code unlocks kiosk");
    assert!(!unlocked.active);
    assert!(!unlocked.auto_enter, "recovery unlock must disable auto_enter");
    assert_eq!(unlocked.failed_attempts, 0);

    // Recovery hash must be cleared from SQLite and cannot be reused.
    assert!(
        db.get_setting(SETTING_RECOVERY_HASH)
            .unwrap()
            .and_then(|v| v.as_str().map(str::to_string))
            .is_none(),
        "recovery hash must be cleared after 1-time use"
    );

    kiosk.enable(&db, None, None).expect("re-lock kiosk");
    let reuse_err = kiosk
        .disable(&db, &recovery_code)
        .expect_err("consumed recovery code must not unlock a second time");
    assert_eq!(reuse_err.code, ErrorCode::Forbidden);
    assert!(kiosk.is_active());

    // Primary password still unlocks.
    kiosk.disable(&db, "study-pass").expect("primary password still works");
    assert!(!kiosk.is_active());
}

#[test]
fn enable_does_not_mark_active_when_platform_hook_fails() {
    let db = DidactumDb::open_in_memory().expect("open in-memory db");
    let (_now, kiosk) = fast_kiosk(1_700_000_000_000);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);

    kiosk.set_platform_hook(Arc::new(move |_| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        Err("simulated AppKit failure".to_string())
    }));

    let err = kiosk
        .enable(&db, Some("pass-1234"), Some(false))
        .expect_err("platform hook failure must propagate");
    assert_eq!(err.code, ErrorCode::Internal);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!kiosk.is_active());
    // The never-delivered password and recovery code must not be stranded in the database.
    assert!(!kiosk.status(&db).expect("status").has_password);
    assert!(db.get_setting(SETTING_PASSWORD_HASH).unwrap().is_none_or(|v| v.is_null()));
    assert!(db.get_setting(SETTING_RECOVERY_HASH).unwrap().is_none_or(|v| v.is_null()));
}

#[test]
fn disable_detailed_reports_whether_the_recovery_code_unlocked() {
    let db = DidactumDb::open_in_memory().expect("open in-memory db");
    let (_now, kiosk) = fast_kiosk(1_700_000_000_000);
    let made = kiosk.set_password(&db, None, "study-pass").expect("set password");

    kiosk.enable(&db, Some("study-pass"), None).expect("enable");
    let (_, via_password) = kiosk.disable_detailed(&db, "study-pass").expect("unlock by password");
    assert!(!via_password);

    kiosk.enable(&db, Some("study-pass"), None).expect("enable again");
    let (status, via_code) = kiosk
        .disable_detailed(&db, &made.recovery_code)
        .expect("unlock by recovery code");
    assert!(via_code);
    assert!(!status.active);
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_native_shim_links_and_handles_null_safely() {
    use didactum_desktop_lib::kiosk::native;

    assert!(!native::is_locked());
    // SAFETY: Passing null explicitly tests the shim's null-pointer guard.
    let enter_err = unsafe { native::enter(std::ptr::null_mut()) };
    assert!(enter_err.is_err());
    assert!(!native::is_locked());
    // SAFETY: Passing null on exit is documented safe and restores defaults when unlocked.
    let exit_res = unsafe { native::exit(std::ptr::null_mut()) };
    assert!(exit_res.is_ok());
}

#[test]
fn airdrop_prompts_may_surface_over_the_lock_only_in_classroom_mode() {
    use didactum_desktop_lib::kiosk::kiosk_may_yield_focus_to as may_yield;

    assert!(may_yield(Some("com.apple.Sharing.AirDropUI"), true));
    assert!(!may_yield(Some("com.apple.Sharing.AirDropUI"), false), "exam mode");
    // "Open in Finder / Photos" and every other app are always reclaimed.
    for escape in [
        "com.apple.finder",
        "com.apple.Safari",
        "com.apple.Photos",
        "com.apple.Preview",
        "com.apple.Notes",
        "com.apple.Terminal",
        "com.apple.systempreferences",
        "com.apple.sharing.airdropui",
        "com.apple.Sharing.AirDropUI.evil",
    ] {
        assert!(!may_yield(Some(escape), true), "{escape}");
    }
    assert!(!may_yield(None, true), "an app with no bundle id");

    let kiosk = KioskManager::new();
    assert!(kiosk.allow_airdrop(), "classroom is the default");
    let pushed = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&pushed);
    kiosk.set_airdrop_policy_hook(Arc::new(move |allow| sink.lock().unwrap().push(allow)));
    kiosk.set_allow_airdrop(false);
    assert!(!kiosk.allow_airdrop());
    assert_eq!(*pushed.lock().unwrap(), [true, false], "AppKit hears the current value and every change");

    #[cfg(target_os = "macos")]
    {
        use didactum_desktop_lib::kiosk::native::window_level_for_airdrop;
        let classroom_level = window_level_for_airdrop(true);
        let exam_level = window_level_for_airdrop(false);
        assert!(
            classroom_level > 20 && classroom_level < 23,
            "classroom kiosk level ({classroom_level}) must sit above Dock (20) and strictly below Notification Center (23)"
        );
        assert_eq!(exam_level, 23, "exam kiosk level stays at NSMainMenuWindowLevel - 1 (23)");
    }
}

#[test]
fn kiosk_frame_fits_notched_macbook_air_and_never_clips_bottom() {
    use didactum_desktop_lib::kiosk::{
        fit_kiosk_frame, kiosk_target_frame, ScreenRect, MIN_KIOSK_FRAME_HEIGHT,
    };

    // MacBook Air 13" M2/M3/M4 notched display (1470x956, 37pt notch band).
    let air_notched = ScreenRect::new(0.0, 0.0, 1470.0, 956.0);
    let fitted_notched = fit_kiosk_frame(air_notched, 37.0, 0.0);
    assert_eq!(fitted_notched, ScreenRect::new(0.0, 0.0, 1470.0, 919.0));
    assert_eq!(fitted_notched.min_y(), 0.0, "bottom edge must stay flush at y=0");
    assert_eq!(fitted_notched.max_y(), 919.0, "top edge must sit flush below notch");

    // Even if AppKit still pushes a notched window down during menu-bar hide animation,
    // the post-clamp brings the bottom edge back to screen.y with zero cutoff.
    let notched_with_shift = fit_kiosk_frame(air_notched, 37.0, 12.0);
    assert_eq!(notched_with_shift, ScreenRect::new(0.0, 0.0, 1470.0, 907.0));
    assert_eq!(notched_with_shift.min_y(), 0.0);

    // MacBook Air 13" M1 non-notched (1440x900, safe_top=0) where AppKit clamps down by 24pt
    // against an unhidden menu bar: bottom must recover to y=0, height=876.
    let air_m1 = ScreenRect::new(0.0, 0.0, 1440.0, 900.0);
    let fitted_m1 = fit_kiosk_frame(air_m1, 0.0, 24.0);
    assert_eq!(fitted_m1, ScreenRect::new(0.0, 0.0, 1440.0, 876.0));
    assert_eq!(fitted_m1.min_y(), 0.0, "bottom edge must never drop below y=0");

    // Secondary external display stacked below primary (negative origin.y = -1080).
    let lower_display = ScreenRect::new(1470.0, -1080.0, 1920.0, 1080.0);
    let fitted_lower = fit_kiosk_frame(lower_display, 0.0, 25.0);
    assert_eq!(fitted_lower, ScreenRect::new(1470.0, -1080.0, 1920.0, 1055.0));
    assert_eq!(fitted_lower.min_y(), -1080.0, "bottom edge must sit flush at -1080");

    // Secondary external display stacked above primary (positive origin.y = 956) with safe_top.
    let upper_display = ScreenRect::new(0.0, 956.0, 2560.0, 1440.0);
    let fitted_upper = fit_kiosk_frame(upper_display, 32.0, 0.0);
    assert_eq!(fitted_upper, ScreenRect::new(0.0, 956.0, 2560.0, 1408.0));
    assert_eq!(fitted_upper.min_y(), 956.0);

    // Guard rails: extreme shift floors at MIN_KIOSK_FRAME_HEIGHT, and non-finite/oversized
    // safe_top values never invert or corrupt the frame.
    let extreme = fit_kiosk_frame(air_m1, 0.0, 850.0);
    assert_eq!(extreme.y, 0.0);
    assert_eq!(extreme.height, MIN_KIOSK_FRAME_HEIGHT);

    assert_eq!(kiosk_target_frame(air_m1, -10.0), air_m1);
    assert_eq!(kiosk_target_frame(air_m1, f64::NAN), air_m1);
    assert_eq!(kiosk_target_frame(air_m1, 900.0), air_m1);
}
