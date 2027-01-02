pub mod agy;
pub mod agents;
pub mod airdrop;
pub mod airplay_bridge;
mod background;
pub mod cast;
pub mod cast_sender;
pub mod cast_lesson;
pub mod cast_study;
pub mod cast_sight;
mod device_id;
pub mod gateway;
pub mod hardware_bench;
pub mod power;
pub mod license;
mod license_account;
mod license_server;
pub mod steward;
pub mod cast_webrtc;
mod chat_turn;
pub mod claude_cli;
pub mod cli_sandbox;
pub mod commands;
pub mod control;
pub mod dock;
pub mod headless;
pub mod hot_update;
pub mod kiosk;
pub mod lesson_builds;
pub mod mcp_control;
pub mod menu;
pub mod phone_drop;
mod product_commands;
pub mod profiles;
pub mod state;
pub mod tasks;
pub mod telemetry;
pub mod tutor_host;
pub mod updater;
pub mod video_decode;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::{Mutex, OnceLock};

use serde_json::json;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};
use tracing_subscriber::EnvFilter;

use crate::state::{AppEvent, AppState, AppStateConfig, AppStateGate};

type ControlSockSlot = Arc<tokio::sync::Mutex<Option<mcp_control::ControlSockServer>>>;

const SETTING_OCR_WARMED_VERSION: &str = "ocr_warmed_version";

/// Runs `warm_up` once per app version and records completion in `machine_db` so later launches
/// of the same version skip it. Returns `true` when the warm-up ran and succeeded.
pub fn warm_up_ocr_once(
    machine_db: &db::DidactumDb,
    app_version: &str,
    warm_up: impl FnOnce() -> Result<(), tutor::TutorError>,
) -> bool {
    let already = machine_db
        .get_setting(SETTING_OCR_WARMED_VERSION)
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_string));
    if already.as_deref() == Some(app_version) {
        return false;
    }
    match warm_up() {
        Ok(()) => {
            let _ = machine_db.set_setting(
                SETTING_OCR_WARMED_VERSION,
                &serde_json::Value::String(app_version.to_string()),
            );
            true
        }
        Err(error) => {
            tracing::debug!(%error, "background OCR warm-up did not complete");
            false
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn spawn_ocr_warmup(state: Arc<AppState>, shut_down: Arc<AtomicBool>) {
    let version = env!("CARGO_PKG_VERSION");
    let already = state
        .machine_db
        .get_setting(SETTING_OCR_WARMED_VERSION)
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_string));
    if already.as_deref() == Some(version) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        // Let the window paint and settle before compiling Vision's text model in the background.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        if shut_down.load(Ordering::SeqCst) {
            return;
        }
        let machine_db = state.machine_db.clone();
        let _ = std::thread::Builder::new()
            .name("ocr-warmup".to_string())
            .spawn(move || {
                // SAFETY: `pthread_set_qos_class_self_np` only adjusts the calling thread's QoS.
                unsafe {
                    libc::pthread_set_qos_class_self_np(
                        libc::qos_class_t::QOS_CLASS_BACKGROUND,
                        0,
                    );
                }
                if warm_up_ocr_once(&machine_db, version, tutor::warm_up_ocr) {
                    tracing::info!(version, "warmed up Vision text recognition for app version");
                }
            });
    });
}

/// Returns the enclosing `.app` bundle directory for `exe_path`, or `None` for non-bundle
/// and Cargo dev/build paths (`target/debug/...`, `target/release/...`).
pub fn enclosing_app_bundle(exe_path: &Path) -> Option<PathBuf> {
    let components: Vec<_> = exe_path.components().collect();
    let in_cargo_target = components.windows(2).any(|w| {
        w[0].as_os_str() == "target"
            && matches!(w[1].as_os_str().to_str(), Some("debug" | "release"))
    });
    if in_cargo_target {
        return None;
    }
    exe_path
        .ancestors()
        .skip(1)
        .find(|p| p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app")))
        .map(Path::to_path_buf)
}

#[cfg(target_os = "macos")]
fn spawn_macos_self_unquarantine() {
    let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) else {
        return;
    };
    let Some(bundle) = enclosing_app_bundle(&exe) else {
        return;
    };
    if bundle.to_string_lossy().contains("/AppTranslocation/") {
        tracing::debug!(
            bundle = %bundle.display(),
            "skipping self-unquarantine on read-only AppTranslocation mount"
        );
        return;
    }
    tauri::async_runtime::spawn(async move {
        let xattr = Path::new(local_engine::bundle::DEFAULT_XATTR_CMD);
        match local_engine::bundle::clear_quarantine_if_present(xattr, &bundle, &exe).await {
            Ok(true) => {
                tracing::info!(
                    bundle = %bundle.display(),
                    attr = local_engine::bundle::QUARANTINE_ATTR,
                    "cleared quarantine attribute from app bundle"
                );
            }
            Ok(false) => {}
            Err(error) => {
                tracing::debug!(
                    bundle = %bundle.display(),
                    attr = local_engine::bundle::QUARANTINE_ATTR,
                    %error,
                    "could not clear quarantine attribute (volume may be read-only)"
                );
            }
        }
    });
}

#[cfg(target_os = "macos")]
static NATIVE_UNLOCK_APP_HANDLE: OnceLock<Mutex<Option<tauri::AppHandle>>> = OnceLock::new();
/// The state the native sleep callback wakes the silent updater through.
#[cfg(target_os = "macos")]
static SLEEP_STATE: OnceLock<Arc<AppState>> = OnceLock::new();

/// `NSWorkspaceWillSleepNotification`: let the silent updater swap a staged build in.
#[cfg(target_os = "macos")]
extern "C" fn on_native_will_sleep() {
    if let Some(state) = SLEEP_STATE.get() {
        state.sleep_notify.notify_one();
    }
}

#[cfg(target_os = "macos")]
extern "C" fn on_native_unlock_requested() {
    if let Some(lock) = NATIVE_UNLOCK_APP_HANDLE.get() {
        if let Ok(guard) = lock.lock() {
            if let Some(handle) = guard.as_ref() {
                if let Some(state) = handle.try_state::<Arc<AppState>>() {
                    state.emit(AppEvent::KioskUnlockRequested);
                } else {
                    let _ = handle.emit(kiosk::EVENT_KIOSK_UNLOCK_REQUESTED, json!({}));
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn apply_native_kiosk_on_main_thread(handle: &tauri::AppHandle, lock: bool) -> Result<(), String> {
    let window = handle
        .get_webview_window("main")
        .or_else(|| handle.webview_windows().into_values().next())
        .ok_or_else(|| "main window not available for kiosk mode".to_string())?;
    let ns_win = window
        .ns_window()
        .map_err(|e| format!("failed to get NSWindow pointer: {e}"))?;
    // SAFETY: `ns_win` is a live `NSWindow *` owned by the Tauri main webview window,
    // and we are executing on the macOS AppKit main thread.
    unsafe {
        if lock {
            kiosk::native::enter(ns_win)
        } else {
            kiosk::native::exit(ns_win)
        }
    }
}

#[cfg(target_os = "macos")]
mod services_native {
    use std::ffi::c_char;

    extern "C" {
        pub fn didactum_services_install(
            cb: Option<extern "C" fn(i32, *const c_char, *const c_char)>,
        );
    }
}

#[cfg(target_os = "macos")]
static SERVICE_APP_HANDLE: OnceLock<Mutex<Option<tauri::AppHandle>>> = OnceLock::new();
#[cfg(target_os = "macos")]
static PENDING_SERVICE_CAPTURES: OnceLock<Mutex<Vec<airdrop::ServiceSelectionInput>>> =
    OnceLock::new();

/// The app's state, waited for while the app is still starting.
#[cfg(target_os = "macos")]
async fn app_state(handle: &tauri::AppHandle) -> Option<Arc<AppState>> {
    if let Some(state) = handle.try_state::<Arc<AppState>>() {
        return Some(state.inner().clone());
    }
    // Cloned out first: the guard must not be held across the wait.
    handle.try_state::<AppStateGate>()?.wait().await.ok()
}

#[cfg(target_os = "macos")]
fn focus_main_window(handle: &tauri::AppHandle) {
    let win = handle
        .get_webview_window("main")
        .or_else(|| handle.webview_windows().into_values().next());
    if let Some(win) = win {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

#[cfg(target_os = "macos")]
fn dispatch_service_selection(state: &Arc<AppState>, input: airdrop::ServiceSelectionInput) {
    let staging_dir = state.data_dir.join("service-inbox");
    match state.airdrop.register_service_selection(&staging_dir, input) {
        Ok(received) => {
            tracing::info!(
                file = %received.filename,
                source_app = received.source_app.as_deref().unwrap_or("unknown"),
                action = received.service_action.map(|a| a.as_str()).unwrap_or(""),
                "macOS Service selection queued"
            );
            state.emit(received.event());
        }
        Err(message) => {
            tracing::warn!(%message, "macOS Service selection rejected");
            state.emit(AppEvent::AirDropWarning { message });
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
extern "C" fn on_native_service_selection(
    mode: i32,
    text_utf8: *const std::ffi::c_char,
    source_app_utf8: *const std::ffi::c_char,
) {
    use std::ffi::CStr;

    let Some(action) = airdrop::ServiceAction::from_mode(mode) else {
        return;
    };
    if text_utf8.is_null() {
        return;
    }
    // SAFETY: `macos_services.m` passes valid NUL-terminated UTF-8 pointers for the duration
    // of this synchronous callback.
    let text = unsafe { CStr::from_ptr(text_utf8) }
        .to_string_lossy()
        .into_owned();
    let source_app = if source_app_utf8.is_null() {
        None
    } else {
        // SAFETY: same as `text_utf8` above when non-null.
        let s = unsafe { CStr::from_ptr(source_app_utf8) }
            .to_string_lossy()
            .trim()
            .to_string();
        (!s.is_empty()).then_some(s)
    };
    let input = airdrop::ServiceSelectionInput {
        action,
        text,
        source_app,
    };

    let handle = SERVICE_APP_HANDLE
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|g| g.clone());

    if let Some(handle) = handle {
        focus_main_window(&handle);
        if let Some(state) = handle.try_state::<Arc<AppState>>() {
            let st = state.inner().clone();
            tauri::async_runtime::spawn(async move {
                let _ = tokio::task::spawn_blocking(move || dispatch_service_selection(&st, input))
                    .await;
            });
            return;
        }
    }

    let queue = PENDING_SERVICE_CAPTURES.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut pending) = queue.lock() {
        pending.push(input);
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn install_macos_services(handle: &tauri::AppHandle) {
    let slot = SERVICE_APP_HANDLE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(handle.clone());
    }
    // SAFETY: called on the main thread during `setup`, registering our C callback once.
    unsafe { services_native::didactum_services_install(Some(on_native_service_selection)) };
}

#[cfg(target_os = "macos")]
static DOCK_APP_HANDLE: OnceLock<tauri::AppHandle> = OnceLock::new();

/// A Dock menu pick: the web app opens the review or the lesson, as from its own menu.
#[cfg(target_os = "macos")]
extern "C" fn on_native_dock_action(action: i32) {
    let Some(handle) = DOCK_APP_HANDLE.get() else {
        return;
    };
    let Some(state) = handle.try_state::<Arc<AppState>>() else {
        return;
    };
    if state.kiosk.is_active() {
        return;
    }
    let payload = match action {
        1 => json!({ "action": dock::ACTION_REVIEW }),
        2 => match state.db().last_active_explainer_id() {
            Ok(Some(id)) => json!({ "action": dock::ACTION_CONTINUE, "explainerId": id }),
            _ => return,
        },
        _ => return,
    };
    focus_main_window(handle);
    let _ = handle.emit(state::EVENT_MENU, payload);
}

#[cfg(target_os = "macos")]
fn install_macos_dock(handle: &tauri::AppHandle) {
    let _ = DOCK_APP_HANDLE.set(handle.clone());
    dock::native::install(on_native_dock_action);
}

fn dock_sink() -> dock::DockSink {
    #[cfg(target_os = "macos")]
    return Box::new(dock::native::show);
    #[cfg(not(target_os = "macos"))]
    Box::new(|_| {})
}

#[cfg(target_os = "macos")]
fn drain_pending_service_captures(handle: &tauri::AppHandle, state: &Arc<AppState>) {
    let pending = PENDING_SERVICE_CAPTURES
        .get()
        .and_then(|q| q.lock().ok())
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    if pending.is_empty() {
        return;
    }
    for input in pending {
        dispatch_service_selection(state, input);
    }
    focus_main_window(handle);
}

#[cfg(target_os = "macos")]
fn wire_macos_kiosk(app_handle: &tauri::AppHandle, state: &Arc<AppState>) {
    let slot = NATIVE_UNLOCK_APP_HANDLE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(app_handle.clone());
    }
    kiosk::native::set_unlock_callback(Some(on_native_unlock_requested));
    let _ = SLEEP_STATE.set(Arc::clone(state));
    kiosk::native::set_sleep_callback(Some(on_native_will_sleep));
    state.set_system_idle_probe(Box::new(kiosk::native::system_idle));
    state
        .kiosk
        .set_airdrop_policy_hook(Arc::new(kiosk::native::set_airdrop_policy));

    let handle_for_guard = app_handle.clone();
    let _ = handle_for_guard.run_on_main_thread(|| {
        kiosk::native::install_terminate_guard();
    });

    let app_handle_for_hook = app_handle.clone();
    state.kiosk.set_platform_hook(Arc::new(move |lock: bool| {
        if kiosk::native::is_main_thread() {
            return apply_native_kiosk_on_main_thread(&app_handle_for_hook, lock);
        }

        let handle = app_handle_for_hook.clone();
        let handle_for_closure = handle.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        handle
            .run_on_main_thread(move || {
                let res = apply_native_kiosk_on_main_thread(&handle_for_closure, lock);
                let _ = tx.send(res);
            })
            .map_err(|e| format!("failed to dispatch kiosk update to main thread: {e}"))?;
        rx.recv()
            .map_err(|_| "main thread dropped kiosk response channel".to_string())?
    }));
}

/// The silent updater swapped a build in: exit through the Kiosk guard (this exit
/// only) and let the helper start the new build, rolling back if it cannot boot.
fn relaunch_into(handle: &tauri::AppHandle, state: &Arc<AppState>, applied: &commands::Applied) {
    let Some(relaunch) = &applied.relaunch else {
        return;
    };
    state.updater_relaunching.store(true, Ordering::SeqCst);
    #[cfg(target_os = "macos")]
    kiosk::native::allow_updater_exit(true);
    if let Err(error) = commands::spawn_relaunch(relaunch) {
        // The new build is in place; the next launch starts it.
        tracing::error!(%error, "could not start the relaunch helper");
    }
    handle.exit(0);
}

/// The last thing a quitting app does: a staged build goes in now (renames only, no
/// relaunch; the next launch confirms it or the boot check rolls it back). Otherwise,
/// or if that fails, a plain shutdown.
async fn finish(state: &Arc<AppState>) {
    if state.updater.ready_live().is_some() {
        if let Err(error) = commands::apply_live_hot_update_off_worker(state, updater::Trigger::Quit).await
        {
            tracing::warn!(%error, "live hot update not activated on quit");
        }
    }
    let quitting_with_update = !state.updater_relaunching.load(Ordering::SeqCst)
        && state.updater.ready().is_some();
    if quitting_with_update {
        state.cast_sender.stop().await;
        state.cast_sight.stop().await;
        state.cast.stop().await;
        if let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) {
            match commands::apply_staged_update(state, updater::Trigger::Quit, &exe).await {
                Ok(applied) => {
                    tracing::info!(version = %applied.version, swap_ms = applied.swap.as_millis() as u64, "update installed on quit");
                    return;
                }
                Err(error) => tracing::warn!(%error, "update not installed on quit"),
            }
        }
    }
    state.shutdown().await;
}

fn hot_not_found_response() -> hot_update::HotProtocolResponse {
    hot_update::HotProtocolResponse {
        status: 404,
        content_type: "text/plain; charset=utf-8",
        body: b"404 Not Found\n".to_vec(),
        rolled_back_version: None,
    }
}

fn build_hot_http_response(resp: hot_update::HotProtocolResponse) -> http::Response<Vec<u8>> {
    http::Response::builder()
        .status(resp.status)
        .header("Content-Type", resp.content_type)
        .header("Cache-Control", "no-store")
        .header("Access-Control-Allow-Origin", "*")
        .header("X-Content-Type-Options", "nosniff")
        .body(resp.body)
        .unwrap_or_else(|_| {
            http::Response::builder()
                .status(500)
                .body(Vec::new())
                .expect("500 fallback response")
        })
}

/// Initializes `AppState`, engine warm/heal tasks, kiosk hooks, and local control.sock
/// off Tauri's main-thread `setup` callback so the desktop window mounts immediately.
async fn finish_desktop_setup(
    app_handle: tauri::AppHandle,
    gate: AppStateGate,
    control_sock_slot: ControlSockSlot,
    shut_down: Arc<AtomicBool>,
) {
    let state = match AppState::init(AppStateConfig::from_env()).await {
        Ok(state) => Arc::new(state),
        Err(error) => {
            tracing::error!(%error, "failed to initialize AppState");
            gate.resolve(Err(error));
            return;
        }
    };

    if shut_down.load(Ordering::SeqCst) {
        state.shutdown().await;
        gate.resolve(Err(protocol::ApiError::unavailable(
            "application is shutting down",
        )));
        return;
    }

    // Dock counts, macOS Services, handouts by AirDrop, OCR of pages and lesson builds are
    // all for studying.
    let study = protocol::product::has_mode("study");

    #[cfg(target_os = "macos")]
    if study {
        drain_pending_service_captures(&app_handle, &state);
    }

    // Subscribe before resolving the state gate so cold-launch RunEvent::Opened links cannot
    // broadcast into zero receivers while startup tasks run.
    let mut rx = state.event_tx.subscribe();

    app_handle.manage(Arc::clone(&state));
    gate.resolve(Ok(Arc::clone(&state)));

    // Pre-warm on-device CLI discovery concurrently so StudioMenu opens instantaneously.
    let prewarm_state = Arc::clone(&state);
    tauri::async_runtime::spawn(async move {
        let _ = tokio::join!(prewarm_state.agy.status(), prewarm_state.claude.status());
    });

    // Compile macOS Vision's text model once per app version on a background-QoS thread.
    #[cfg(target_os = "macos")]
    if study {
        spawn_ocr_warmup(Arc::clone(&state), Arc::clone(&shut_down));
    }
    // From here on a Rust panic is written to machine.db before the process dies.
    telemetry::install_panic_hook(state.telemetry.clone());

    // The Dock badge follows the due count: on every library, profile or language change, and
    // when the next card falls due.
    let dock = study.then(|| dock::Dock::new(dock_sink()));
    if let Some(dock) = dock.clone() {
        let state = Arc::clone(&state);
        tauri::async_runtime::spawn(async move {
            loop {
                let (dock, state) = (Arc::clone(&dock), Arc::clone(&state));
                let rest = tauri::async_runtime::spawn_blocking(move || dock.tick(&state))
                    .await
                    .unwrap_or(std::time::Duration::from_secs(60));
                tokio::time::sleep(rest).await;
            }
        });
    }

    // Bridge all backend AppEvents to Tauri window listeners.
    let bridge_handle = app_handle.clone();
    let bridge_dock = dock.map(|dock| (dock, Arc::clone(&state)));
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if ev.is_learner_activity() {
                        if let Some(state) = bridge_handle.try_state::<Arc<AppState>>() {
                            state.touch_activity();
                        }
                    }
                    if let Some((dock, state)) = bridge_dock.as_ref().filter(|_| dock::event_changes_dock(&ev)) {
                        let (dock, state) = (Arc::clone(dock), Arc::clone(state));
                        tauri::async_runtime::spawn_blocking(move || {
                            dock.tick(&state);
                        });
                    }
                    if let AppEvent::StagePulse { kind, .. } = &ev {
                        tutor_host::perform_stage_pulse_haptic(kind);
                    }
                    if let AppEvent::LanguageChanged(locale) = &ev {
                        let (handle, locale) = (bridge_handle.clone(), *locale);
                        let _ = bridge_handle.run_on_main_thread(move || {
                            if let Err(err) = menu::install(&handle, locale) {
                                tracing::warn!(error = %err, "could not relabel the menu bar");
                            }
                        });
                    }
                    let _ = bridge_handle.emit(ev.name(), ev.payload());
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "Tauri event bridge lagged");
                    let _ = bridge_handle.emit(AppEvent::Resync.name(), AppEvent::Resync.payload());
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let learner_locale = state.showings.locale();
    if learner_locale != protocol::locale::LOCALES[0] {
        let handle = app_handle.clone();
        let _ = app_handle.run_on_main_thread(move || {
            if let Err(err) = menu::install(&handle, learner_locale) {
                tracing::warn!(error = %err, "could not relabel the menu bar");
            }
        });
    }

    #[cfg(target_os = "macos")]
    wire_macos_kiosk(&app_handle, &state);

    if std::env::var_os(protocol::brand_env!("DATA_DIR")).is_none() {
        if let Some(cache) = dirs::cache_dir() {
            state.set_share_cache_dir(cache.join(protocol::brand::SLUG));
        }
    }
    state.schedule_orphan_sweep();
    if study {
        state.steward.schedule_sweep(&state);
        state.builds.start(&state);
        if let Some(config) = airdrop::AirDropConfig::from_env() {
            Arc::clone(&state).start_airdrop_watcher(config);
        }
    }

    // Stage updates quietly while the learner studies; they go in on quit, on sleep,
    // or once nobody has touched the Mac for a while.
    tauri::async_runtime::spawn(commands::stage_updates_in_background(Arc::clone(&state)));
    tauri::async_runtime::spawn(product_commands::resume_agent_gateway(Arc::clone(&state)));
    hardware_bench::recall_speeds(&state);
    tauri::async_runtime::spawn(Arc::clone(&state.power).watch_battery());
    tauri::async_runtime::spawn(hardware_bench::submit_in_background(Arc::clone(&state)));
    tauri::async_runtime::spawn(hardware_bench::follow_advice(Arc::clone(&state)));
    tauri::async_runtime::spawn(license_server::refresh_in_background(Arc::clone(&state)));
    if let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) {
        let handle = app_handle.clone();
        let relaunch_state = Arc::clone(&state);
        tauri::async_runtime::spawn(commands::apply_updates_when_idle(
            Arc::clone(&state),
            exe,
            move |applied| relaunch_into(&handle, &relaunch_state, &applied),
        ));
    }

    // Warm the engine so the first message finds it up.
    let warm_local_engine = state.local_engine.clone();
    let probing = Arc::clone(&state);
    tauri::async_runtime::spawn(async move {
        if let Err(error) = warm_local_engine.ensure_started().await {
            tracing::warn!(%error, "could not warm the engine at launch");
        }
        // Behind the warm-up, so the first message never waits for it.
        hardware_bench::probe_bandwidth(&probing).await;
    });

    // Self-heal engine crashes and GPU hangs (bounded circuit breaker) and re-attach a connected
    // server. Every 5 s, so that a hung engine is back within 15.
    let healing = Arc::clone(&state);
    tauri::async_runtime::spawn(async move {
        let changed = |status| healing.emit(AppEvent::LocalEngineStatus(status));
        healing
            .local_engine
            .run_self_heal_loop(std::time::Duration::from_secs(5), changed, std::future::pending())
            .await;
    });

    // Anonymous diagnostics: queued with consent, sent only with Strict Offline Mode off.
    let hw_state = Arc::clone(&state);
    tauri::async_runtime::spawn(state.telemetry.clone().run(move || {
        let status = hw_state.local_engine.status();
        let version = status.local_engine_version.clone().or_else(|| hw_state.local_engine.engine_version());
        hw_state.telemetry.set_local_engine_version(version.clone());
        Some(telemetry::hardware_snapshot(
            &status.hardware,
            version.as_deref(),
            status.install_source.as_deref(),
            status.active_model.as_deref(),
        ))
    }));

    // After an update: report how it went, and put the learner back where they were
    // (Kiosk Mode included) before anything else reads the active profile.
    let running_app = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .ok()
        .and_then(|exe| updater::locate_app(&exe).ok());
    let resumed = commands::resume_after_update(&state, running_app.as_deref());
    if resumed != commands::ResumeReport::default() {
        tracing::info!(?resumed, "resumed after an update");
    }

    // Auto-enter Kiosk Mode at launch only when explicitly enabled AND a password is set.
    match state.kiosk.status(&state.machine_db) {
        Ok(status) if status.auto_enter && status.has_password && !state.kiosk.is_active() => {
            if let Err(err) = state.kiosk.enable(&state.machine_db, None, None) {
                tracing::warn!(error = %err, "failed to auto-enter kiosk mode at startup");
            }
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(error = %err, "failed to read kiosk status at startup");
        }
    }

    // Zero-config local Unix-domain socket (`<data_dir>/control.sock`, `0700` dir, `0600` sock)
    // active by default on desktop launch, peer-authenticated via macOS `LOCAL_PEERTOKEN` +
    // `SecCodeCopyGuestWithAttributes` + `SecCodeCheckValidity`.
    state.control.set_app_handle(app_handle.clone());
    let sock_cfg = mcp_control::ControlSockConfig::default_tutor_live(&state.data_dir);
    match mcp_control::ControlSockServer::spawn(
        Arc::clone(&state),
        sock_cfg,
        Some(app_handle.clone()),
    )
    .await
    {
        Ok(sock_server) => {
            if shut_down.load(Ordering::SeqCst) {
                sock_server.shutdown().await;
            } else {
                *control_sock_slot.lock().await = Some(sock_server);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "could not start default control.sock listener");
        }
    }
    let _ = std::fs::remove_file(state.data_dir.join("mcp-control.json"));
}

fn shutdown_desktop_runtime(app_handle: &tauri::AppHandle) {
    tauri::async_runtime::block_on(async {
        if let Some(sock_slot) = app_handle.try_state::<ControlSockSlot>() {
            if let Some(sock_server) = sock_slot.lock().await.take() {
                sock_server.shutdown().await;
            }
        }
        if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
            finish(&state).await;
        } else if let Some(gate) = app_handle.try_state::<AppStateGate>() {
            if let Ok(Ok(state)) =
                tokio::time::timeout(std::time::Duration::from_secs(5), gate.wait()).await
            {
                finish(&state).await;
            }
        }
    });
}

pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .try_init();

    let shut_down = Arc::new(AtomicBool::new(false));
    let shut_down_for_setup = Arc::clone(&shut_down);
    let shut_down_for_run = Arc::clone(&shut_down);

    let app = tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol(protocol::brand::HOT_SCHEME, |ctx, request, responder| {
            let handle = ctx.app_handle().clone();
            let path = request.uri().path().to_string();
            tauri::async_runtime::spawn(async move {
                let resp = if let Some(state) = handle.try_state::<Arc<AppState>>() {
                    state.serve_hot_protocol(&path)
                } else if let Some(gate) = handle.try_state::<AppStateGate>() {
                    match gate.wait().await {
                        Ok(state) => state.serve_hot_protocol(&path),
                        Err(_) => hot_not_found_response(),
                    }
                } else {
                    hot_not_found_response()
                };
                responder.respond(build_hot_http_response(resp));
            });
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if let Some(state) = window.app_handle().try_state::<Arc<AppState>>() {
                    if state.kiosk.is_active() {
                        api.prevent_close();
                        state.emit(AppEvent::KioskUnlockRequested);
                    }
                }
            }
        })
        .setup(move |app| {
            let gate = AppStateGate::new();
            let control_sock_slot: ControlSockSlot = Arc::new(tokio::sync::Mutex::new(None));
            app.manage(gate.clone());
            app.manage(Arc::clone(&control_sock_slot));

            // Install the native menu bar immediately; relabeled once the learner profile loads.
            menu::install(app.handle(), protocol::locale::LOCALES[0])?;

            app.on_menu_event(|handle, event| {
                let id = event.id().as_ref();
                match id {
                    "quit_app" => {
                        if let Some(state) = handle.try_state::<Arc<AppState>>() {
                            if state.kiosk.is_active() {
                                state.emit(AppEvent::KioskUnlockRequested);
                                return;
                            }
                        }
                        handle.exit(0);
                    }
                    "new_chat" | "search_library" | "toggle_sidebar" | "refresh_view" | "kiosk_toggle" => {
                        let _ = handle.emit(state::EVENT_MENU, json!({ "action": id }));
                    }
                    _ => {}
                }
            });

            #[cfg(target_os = "macos")]
            spawn_macos_self_unquarantine();

            #[cfg(target_os = "macos")]
            if protocol::product::has_mode("study") {
                install_macos_services(app.handle());
                install_macos_dock(app.handle());
            }

            #[cfg(target_os = "macos")]
            if let Err(err) = control::native::install(app.handle()) {
                tracing::warn!(%err, "could not install native control probe");
            }

            let app_handle = app.handle().clone();
            let shut_down = Arc::clone(&shut_down_for_setup);
            tauri::async_runtime::spawn(async move {
                finish_desktop_setup(app_handle, gate, control_sock_slot, shut_down)
                    .await;
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::didactum_invoke,
        ])
        .build(tauri::generate_context!())
        .expect("error while building the app");

    app.run(move |app_handle, event| match event {
        RunEvent::ExitRequested { api, .. } => {
            if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
                // Kiosk Mode holds every exit but the updater's own relaunch.
                if !state.may_exit() {
                    api.prevent_exit();
                    state.emit(AppEvent::KioskUnlockRequested);
                    return;
                }
            }
            if !shut_down_for_run.swap(true, Ordering::SeqCst) {
                shutdown_desktop_runtime(app_handle);
            }
        }
        // "Open with Didactum" and files dropped on the Dock icon join the AirDrop queue.
        #[cfg(target_os = "macos")]
        RunEvent::Opened { urls } => {
            if let Some(link) = urls.iter().find_map(license_server::link) {
                focus_main_window(app_handle);
                let handle = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(state) = app_state(&handle).await {
                        license_server::follow(&state, link).await;
                    }
                });
            }
            let paths: Vec<PathBuf> = urls.iter().filter_map(|url| url.to_file_path().ok()).collect();
            if !paths.is_empty() {
                let handle = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    let Some(state) = app_state(&handle).await else {
                        return;
                    };
                    for path in paths {
                        let st = Arc::clone(&state);
                        let _ = tokio::task::spawn_blocking(move || match st.airdrop.register_opened(&path) {
                            Ok(received) => st.emit(received.event()),
                            Err(message) => st.emit(AppEvent::AirDropWarning { message }),
                        })
                        .await;
                    }
                });
            }
        }
        RunEvent::Exit if !shut_down_for_run.swap(true, Ordering::SeqCst) => {
            shutdown_desktop_runtime(app_handle);
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::enclosing_app_bundle;
    use std::path::{Path, PathBuf};

    #[test]
    fn enclosing_app_bundle_detects_installed_apps_and_skips_dev_paths() {
        assert_eq!(
            enclosing_app_bundle(Path::new(
                "/Applications/Didactum.app/Contents/MacOS/didactum-desktop"
            )),
            Some(PathBuf::from("/Applications/Didactum.app"))
        );
        assert_eq!(
            enclosing_app_bundle(Path::new(
                "/Volumes/Classroom/Didactum.app/Contents/MacOS/didactum-desktop"
            )),
            Some(PathBuf::from("/Volumes/Classroom/Didactum.app"))
        );
        assert_eq!(
            enclosing_app_bundle(Path::new("/workspace/didactum-app/target/debug/didactum-desktop")),
            None
        );
        assert_eq!(
            enclosing_app_bundle(Path::new("target/debug/didactum-desktop")),
            None
        );
        assert_eq!(
            enclosing_app_bundle(Path::new(
                "/workspace/didactum-app/target/release/bundle/macos/Didactum.app/Contents/MacOS/didactum-desktop"
            )),
            None
        );
        assert_eq!(
            enclosing_app_bundle(Path::new("/usr/local/bin/didactum-desktop")),
            None
        );
        assert_eq!(
            enclosing_app_bundle(Path::new("/Applications/Didactum.app")),
            None
        );
    }

    #[test]
    fn ocr_warmup_runs_once_per_app_version() {
        let db = db::DidactumDb::open_in_memory().expect("open in-memory db");
        let mut runs = 0u32;

        // Failed warm-up does not record the version, so the next launch retries.
        assert!(!super::warm_up_ocr_once(&db, "1.2.0", || {
            runs += 1;
            Err(tutor::TutorError::Media("transient".into()))
        }));
        assert_eq!(runs, 1);

        // First successful warm-up runs and records the version.
        assert!(super::warm_up_ocr_once(&db, "1.2.0", || {
            runs += 1;
            Ok(())
        }));
        assert_eq!(runs, 2);

        // Same version skips on subsequent launches.
        assert!(!super::warm_up_ocr_once(&db, "1.2.0", || {
            runs += 1;
            Ok(())
        }));
        assert_eq!(runs, 2);

        // A new app version warms up again.
        assert!(super::warm_up_ocr_once(&db, "1.2.1", || {
            runs += 1;
            Ok(())
        }));
        assert_eq!(runs, 3);
    }
}
