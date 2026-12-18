pub mod agy;
pub mod airdrop;
pub mod airplay_bridge;
mod background;
pub mod cast;
pub mod cast_sender;
pub mod cast_lesson;
pub mod cast_study;
pub mod cast_sight;
pub mod steward;
pub mod cast_webrtc;
pub mod claude_cli;
pub mod cli_sandbox;
pub mod commands;
pub mod headless;
pub mod hot_update;
pub mod kiosk;
pub mod mcp_control;
pub mod menu;
pub mod phone_drop;
pub mod profiles;
pub mod state;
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

type McpSlot = Arc<tokio::sync::Mutex<Option<mcp_control::McpControlServer>>>;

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
fn self_unquarantine_bundle(bundle: &Path, exe: &Path) {
    use std::process::{Command, Stdio};

    let has_quarantine = |target: &Path| -> bool {
        Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };

    if !has_quarantine(bundle) && !has_quarantine(exe) {
        return;
    }

    match Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {
            tracing::info!(bundle = %bundle.display(), "cleared com.apple.quarantine from app bundle");
        }
        Ok(status) => {
            tracing::debug!(
                bundle = %bundle.display(),
                code = status.code(),
                "could not clear com.apple.quarantine (volume may be read-only)"
            );
        }
        Err(error) => {
            tracing::debug!(
                bundle = %bundle.display(),
                %error,
                "failed to invoke xattr for self-unquarantine"
            );
        }
    }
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
    let _ = std::thread::Builder::new()
        .name("didactum-unquarantine".into())
        .spawn(move || {
            self_unquarantine_bundle(&bundle, &exe);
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

/// Initializes `AppState`, oMLX warm/heal tasks, kiosk hooks, and optional MCP control
/// off Tauri's main-thread `setup` callback so the desktop window mounts immediately.
async fn finish_desktop_setup(
    app_handle: tauri::AppHandle,
    gate: AppStateGate,
    mcp_slot: McpSlot,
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

    app_handle.manage(Arc::clone(&state));
    gate.resolve(Ok(Arc::clone(&state)));

    // Pre-warm on-device CLI discovery concurrently so StudioMenu opens instantaneously.
    let prewarm_state = Arc::clone(&state);
    tauri::async_runtime::spawn(async move {
        let _ = tokio::join!(prewarm_state.agy.status(), prewarm_state.claude.status());
    });
    // From here on a Rust panic is written to machine.db before the process dies.
    telemetry::install_panic_hook(state.telemetry.clone(), Some(state.omlx.log_ring()));

    // Bridge all backend AppEvents to Tauri window listeners.
    let mut rx = state.event_tx.subscribe();
    let bridge_handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if ev.is_learner_activity() {
                        if let Some(state) = bridge_handle.try_state::<Arc<AppState>>() {
                            state.touch_activity();
                        }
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

    state.steward.schedule_sweep(&state);
    if let Some(config) = airdrop::AirDropConfig::from_env() {
        Arc::clone(&state).start_airdrop_watcher(config);
    }

    // Stage updates quietly while the learner studies; they go in on quit, on sleep,
    // or once nobody has touched the Mac for a while.
    tauri::async_runtime::spawn(commands::stage_updates_in_background(Arc::clone(&state)));
    if let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) {
        let handle = app_handle.clone();
        let relaunch_state = Arc::clone(&state);
        tauri::async_runtime::spawn(commands::apply_updates_when_idle(
            Arc::clone(&state),
            exe,
            move |applied| relaunch_into(&handle, &relaunch_state, &applied),
        ));
    }

    // Warm an installed managed oMLX so the first message finds it up.
    let warm_omlx = state.omlx.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = warm_omlx.ensure_started().await {
            tracing::warn!(%error, "could not warm oMLX at launch");
        }
    });

    // Self-heal managed oMLX crashes (bounded circuit breaker) and re-attach external oMLX.
    let heal_omlx = state.omlx.clone();
    tauri::async_runtime::spawn(async move {
        heal_omlx
            .run_self_heal_loop(std::time::Duration::from_secs(15), std::future::pending())
            .await;
    });

    // Anonymous diagnostics: queued with consent, sent only with Strict Offline Mode off.
    let hw_state = Arc::clone(&state);
    tauri::async_runtime::spawn(state.telemetry.clone().run(move || {
        let status = hw_state.omlx.status();
        hw_state.telemetry.set_omlx_version(status.omlx_version.clone());
        Some(telemetry::hardware_snapshot(
            &status.hardware,
            status.omlx_version.as_deref(),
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

    // Optional loopback MCP control server — strictly opt-in via DIDACTUM_MCP=1 or
    // DIDACTUM_CONTROL_PORT. Never enabled in normal user launches.
    if let Some(mcp_cfg) =
        mcp_control::McpControlConfig::from_env(mcp_control::ControlMode::Desktop)
    {
        match mcp_control::McpControlServer::spawn(
            Arc::clone(&state),
            mcp_cfg,
            Some(app_handle),
        )
        .await
        {
            Ok(server) => {
                if shut_down.load(Ordering::SeqCst) {
                    server.shutdown().await;
                } else {
                    *mcp_slot.lock().await = Some(server);
                }
            }
            Err(error) => {
                tracing::error!(%error, "failed to start MCP control server");
            }
        }
    }
}

fn shutdown_desktop_runtime(app_handle: &tauri::AppHandle) {
    tauri::async_runtime::block_on(async {
        if let Some(mcp_slot) = app_handle.try_state::<McpSlot>() {
            if let Some(server) = mcp_slot.lock().await.take() {
                server.shutdown().await;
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
        .register_asynchronous_uri_scheme_protocol("didactum-hot", |ctx, request, responder| {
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
            let mcp_slot: McpSlot = Arc::new(tokio::sync::Mutex::new(None));
            app.manage(gate.clone());
            app.manage(Arc::clone(&mcp_slot));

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
                        let _ = handle.emit("didactum:menu", json!({ "action": id }));
                    }
                    _ => {}
                }
            });

            #[cfg(target_os = "macos")]
            spawn_macos_self_unquarantine();

            let app_handle = app.handle().clone();
            let shut_down = Arc::clone(&shut_down_for_setup);
            tauri::async_runtime::spawn(async move {
                finish_desktop_setup(app_handle, gate, mcp_slot, shut_down).await;
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::didactum_invoke,
            commands::get_app_info,
            commands::get_settings,
            commands::update_settings,
            commands::omlx_status,
            commands::omlx_models,
            commands::omlx_install,
            commands::omlx_start,
            commands::omlx_stop,
            commands::omlx_download_model,
            commands::omlx_import_local_model,
            commands::omlx_set_offline_mode,
            commands::omlx_set_api_key,
            commands::omlx_set_active_model,
            commands::omlx_check_update,
            commands::omlx_update,
            commands::agy_status,
            commands::agy_refresh_models,
            commands::claude_status,
            commands::engines_status,
            commands::set_inference_selection,
            commands::app_update_status,
            commands::app_update_check,
            commands::app_update_stage,
            commands::app_update_apply,
            commands::app_update_open_installer,
            commands::app_update_set_source,
            commands::app_update_set_channel,
            commands::app_update_resume,
            commands::app_hot_boot_ok,
            commands::app_hot_boot_failed,
            commands::kiosk_status,
            commands::kiosk_set_password,
            commands::kiosk_set_auto_enter,
            commands::kiosk_enable,
            commands::kiosk_disable,
            commands::profiles_list,
            commands::profiles_create,
            commands::profiles_switch,
            commands::profiles_rename,
            commands::profiles_delete,
            commands::get_learner_profile,
            commands::update_learner_profile,
            commands::list_subjects_tree,
            commands::upsert_subject,
            commands::upsert_topic,
            commands::delete_subject,
            commands::delete_topic,
            commands::syllabus_list,
            commands::syllabus_get_active,
            commands::get_syllabus_coverage,
            commands::syllabus_set_active,
            commands::syllabus_import_text,
            commands::syllabus_import_file,
            commands::syllabus_delete,
            commands::reclassify_uncategorized_explainers,
            commands::reclassify_undo,
            commands::list_explainers,
            commands::get_explainer,
            commands::open_explainer_showing,
            commands::organize_explainer,
            commands::delete_explainer,
            commands::list_concept_graph,
            commands::list_retrievability,
            commands::weakest_prerequisite,
            commands::export_explainer_html,
            commands::search_library,
            commands::explainer_store_patch,
            commands::explainer_action,
            commands::list_due_flashcards,
            commands::list_practice_candidates,
            commands::list_open_misconceptions,
            commands::forge_trap_exam,
            commands::resolve_misconception,
            commands::forge_subject_exam,
            commands::submit_subject_exam,
            commands::rate_flashcard,
            commands::undo_flashcard_rating,
            commands::get_study_stats,
            commands::list_conversations,
            commands::create_conversation,
            commands::delete_conversation,
            commands::list_messages,
            commands::upload_attachment,
            commands::open_attachment_showing,
            commands::ingest_airdrop_file,
            commands::share_app_via_airdrop,
            commands::send_chat_message,
            commands::stop_chat_generation,
            commands::cast_status,
            commands::cast_start,
            commands::cast_stop,
            commands::cast_set_sight_enabled,
            commands::cast_latest_frame,
            commands::cast_list_snapshots,
            commands::cast_get_snapshot,
            commands::cast_capture_now,
            commands::cast_clear_snapshots,
            commands::cast_prepare_deck_context,
            commands::cast_build_deck,
            commands::cast_reset_trusted_devices,
            commands::cast_set_airplay_policy,
            commands::cast_update_deck_state,
            commands::cast_share_lesson,
            commands::cast_unshare_lesson,
            commands::cast_sight_status,
            commands::cast_sight_pause,
            commands::cast_sight_analyze_now,
            commands::cast_sight_dismiss,
            commands::cast_sight_clear,
            commands::cast_sight_transcript,
            commands::cast_speech_status,
            commands::speak_text,
            commands::speak_stop,
            commands::voice_dictation_start,
            commands::voice_dictation_stop,
            commands::voice_dictation_poll,
            commands::cast_discover_peers,
            commands::cast_send_status,
            commands::cast_send_start,
            commands::cast_send_stop,
            commands::open_privacy_settings,
            commands::phone_drop_start,
            commands::phone_drop_stop,
            commands::telemetry_record_explainer,
            commands::telemetry_report_frontend_error,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Didactum");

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
            let paths: Vec<PathBuf> = urls.iter().filter_map(|url| url.to_file_path().ok()).collect();
            if !paths.is_empty() {
                let handle = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    let state = if let Some(state) = handle.try_state::<Arc<AppState>>() {
                        state.inner().clone()
                    } else if let Some(gate) = handle.try_state::<AppStateGate>() {
                        let Ok(state) = gate.wait().await else {
                            return;
                        };
                        state
                    } else {
                        return;
                    };
                    for path in paths {
                        let st = Arc::clone(&state);
                        let _ = tokio::task::spawn_blocking(move || match st.airdrop.register(&path) {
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
}
