pub mod airdrop;
pub mod commands;
pub mod headless;
pub mod kiosk;
pub mod menu;
pub mod profiles;
pub mod state;
pub mod telemetry;
pub mod tutor_host;
pub mod updater;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::{Mutex, OnceLock};

use serde_json::json;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};
use tracing_subscriber::EnvFilter;

use crate::state::{AppEvent, AppState, AppStateConfig};

#[cfg(target_os = "macos")]
static NATIVE_UNLOCK_APP_HANDLE: OnceLock<Mutex<Option<tauri::AppHandle>>> = OnceLock::new();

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
fn wire_macos_kiosk(app: &tauri::App, state: &Arc<AppState>) {
    let slot = NATIVE_UNLOCK_APP_HANDLE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(app.handle().clone());
    }
    kiosk::native::set_unlock_callback(Some(on_native_unlock_requested));
    state
        .kiosk
        .set_airdrop_policy_hook(Arc::new(kiosk::native::set_airdrop_policy));

    let handle_for_guard = app.handle().clone();
    let _ = handle_for_guard.run_on_main_thread(|| {
        kiosk::native::install_terminate_guard();
    });

    let app_handle_for_hook = app.handle().clone();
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

pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .try_init();

    let shut_down = Arc::new(AtomicBool::new(false));
    let shut_down_for_run = Arc::clone(&shut_down);

    let app = tauri::Builder::default()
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
        .setup(|app| {
            let state = tauri::async_runtime::block_on(AppState::init(AppStateConfig::from_env()))
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            let state = Arc::new(state);
            app.manage(Arc::clone(&state));
            // From here on a Rust panic is written to machine.db before the process dies.
            telemetry::install_panic_hook(state.telemetry.clone(), Some(state.omlx.log_ring()));

            // Bridge all backend AppEvents to Tauri window listeners.
            let mut rx = state.event_tx.subscribe();
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(ev) => {
                            if let AppEvent::LanguageChanged(locale) = &ev {
                                let (handle, locale) = (app_handle.clone(), *locale);
                                let _ = app_handle.run_on_main_thread(move || {
                                    if let Err(err) = menu::install(&handle, locale) {
                                        tracing::warn!(error = %err, "could not relabel the menu bar");
                                    }
                                });
                            }
                            let _ = app_handle.emit(ev.name(), ev.payload());
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "Tauri event bridge lagged");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            // Native menu bar in the learner's language; rebuilt when it changes.
            menu::install(app.handle(), state.showings.locale())?;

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
                    "new_chat" | "search_library" | "toggle_sidebar" | "kiosk_toggle" => {
                        let _ = handle.emit("didactum:menu", json!({ "action": id }));
                    }
                    _ => {}
                }
            });

            #[cfg(target_os = "macos")]
            wire_macos_kiosk(app, &state);

            // Its own task: a lesson being generated never delays an AirDropped file.
            if let Some(config) = airdrop::AirDropConfig::from_env() {
                let watcher_state = Arc::clone(&state);
                tauri::async_runtime::block_on(async move {
                    watcher_state.start_airdrop_watcher(config);
                });
            }

            // Stage updates quietly while the learner studies; applying waits for them.
            tauri::async_runtime::spawn(commands::stage_updates_in_background(Arc::clone(&state)));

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

            // Auto-enter Kiosk Mode at launch only when explicitly enabled AND a password is set.
            match state.kiosk.status(&state.machine_db) {
                Ok(status) if status.auto_enter && status.has_password => {
                    if let Err(err) = state.kiosk.enable(&state.machine_db, None, None) {
                        tracing::warn!(error = %err, "failed to auto-enter kiosk mode at startup");
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "failed to read kiosk status at startup");
                }
            }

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
            commands::omlx_set_active_model,
            commands::omlx_check_update,
            commands::omlx_update,
            commands::app_update_status,
            commands::app_update_check,
            commands::app_update_stage,
            commands::app_update_apply,
            commands::app_update_set_source,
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
            commands::export_explainer_html,
            commands::search_library,
            commands::explainer_store_patch,
            commands::explainer_action,
            commands::list_due_flashcards,
            commands::rate_flashcard,
            commands::get_study_stats,
            commands::list_conversations,
            commands::create_conversation,
            commands::delete_conversation,
            commands::list_messages,
            commands::upload_attachment,
            commands::ingest_airdrop_file,
            commands::share_app_via_airdrop,
            commands::send_chat_message,
            commands::stop_chat_generation,
            commands::telemetry_record_explainer,
            commands::telemetry_report_frontend_error,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Didactum");

    app.run(move |app_handle, event| match event {
        RunEvent::ExitRequested { api, .. } => {
            if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
                if state.kiosk.is_active() {
                    api.prevent_exit();
                    state.emit(AppEvent::KioskUnlockRequested);
                    return;
                }
                if !shut_down_for_run.swap(true, Ordering::SeqCst) {
                    tauri::async_runtime::block_on(state.shutdown());
                }
            }
        }
        // "Open with Didactum" and files dropped on the Dock icon join the AirDrop queue.
        #[cfg(target_os = "macos")]
        RunEvent::Opened { urls } => {
            if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
                for path in urls.iter().filter_map(|url| url.to_file_path().ok()) {
                    match state.airdrop.register(&path) {
                        Ok(received) => state.emit(received.event()),
                        Err(message) => state.emit(AppEvent::AirDropWarning { message }),
                    }
                }
            }
        }
        RunEvent::Exit if !shut_down_for_run.swap(true, Ordering::SeqCst) => {
            if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
                tauri::async_runtime::block_on(state.shutdown());
            }
        }
        _ => {}
    });
}
